#![allow(clippy::unwrap_used, clippy::expect_used)]
use hyprrecal_desktop_native::adapters::artifacts::FsArtifacts;
use hyprrecal_desktop_native::adapters::descriptions::FsDescriptions;
use hyprrecal_desktop_native::adapters::query;
use hyprrecal_desktop_native::adapters::runtime::{FixedClock, MapSecrets};
use hyprrecal_desktop_native::adapters::store::Store;
use hyprrecal_desktop_native::daemon::ports::{DaemonDeps, SkipPolicy};
use hyprrecal_desktop_native::daemon::{config::Config, pipeline::Pipeline};
use std::{fs, sync::Arc, time::Duration};
use tempfile::TempDir;

/// Deterministic daemon dependencies: fixed clock, temp data dir, no secrets
/// and disabled inference workers. Nothing touches the process environment.
fn test_deps(data_dir: &std::path::Path) -> DaemonDeps {
    use hyprrecal_desktop_native::daemon::ports::{
        EmbeddingClient, LlmClient, OcrClient, OcrResponse, RunSink, VectorSink, WorkerAdapters,
    };

    #[derive(Default)]
    struct DisabledWorkers;

    #[async_trait::async_trait]
    impl OcrClient for DisabledWorkers {
        fn ocr_enabled(&self) -> bool {
            false
        }
        fn model_id(&self) -> String {
            "disabled".to_string()
        }
        async fn ocr(&self, _: &[u8], _: &str) -> anyhow::Result<OcrResponse> {
            anyhow::bail!("disabled")
        }
    }
    #[async_trait::async_trait]
    impl EmbeddingClient for DisabledWorkers {
        fn embeddings_enabled(&self) -> bool {
            false
        }
        fn model_id(&self) -> String {
            "disabled".to_string()
        }
        async fn embed(
            &self,
            _: &[String],
        ) -> anyhow::Result<hyprrecal_desktop_native::daemon::ports::EmbeddingResponse> {
            anyhow::bail!("disabled")
        }
    }
    #[async_trait::async_trait]
    impl VectorSink for DisabledWorkers {
        fn vector_store_enabled(&self) -> bool {
            false
        }
        async fn upsert(&self, _: &str, _: &[f32], _: &serde_json::Value) -> anyhow::Result<()> {
            anyhow::bail!("disabled")
        }
    }
    #[async_trait::async_trait]
    impl LlmClient for DisabledWorkers {
        async fn llm(
            &self,
            _: Vec<serde_json::Value>,
            _: Vec<serde_json::Value>,
        ) -> anyhow::Result<serde_json::Value> {
            anyhow::bail!("disabled")
        }
    }
    #[async_trait::async_trait]
    impl hyprrecal_desktop_native::daemon::ports::ScreenCapture for DisabledWorkers {
        async fn capture(
            &self,
            _: Option<hyprrecal_desktop_native::daemon::capture::CaptureRegion>,
        ) -> anyhow::Result<hyprrecal_desktop_native::daemon::capture::CaptureResult> {
            anyhow::bail!("disabled")
        }
    }
    #[async_trait::async_trait]
    impl RunSink for DisabledWorkers {
        async fn insert_run(&self, _: &serde_json::Value) -> anyhow::Result<()> {
            Ok(())
        }
    }

    DaemonDeps {
        clock: Arc::new(FixedClock(1_700_000_000_000)),
        secrets: Arc::new(MapSecrets::default()),
        artifacts: Arc::new(FsArtifacts::new(data_dir.to_path_buf())),
        descriptions: Arc::new(FsDescriptions::new(data_dir)),
        metadata: Arc::new(hyprrecal_desktop_native::daemon::providers::EmbeddedCatalog),
        runs: Arc::new(DisabledWorkers),
        screenshots: Arc::new(DisabledWorkers),
        images: Arc::new(hyprrecal_desktop_native::adapters::capture::PngEncoder),
        workers: WorkerAdapters {
            ocr: Arc::new(DisabledWorkers),
            embeddings: Arc::new(DisabledWorkers),
            vector: Arc::new(DisabledWorkers),
            llm: Arc::new(DisabledWorkers),
        },
        focus: None,
    }
}

/// Retry briefly so close -> reopen/query sequences stay deterministic across
/// filesystem lock handoff.
fn retry_while_locked<T>(mut f: impl FnMut() -> anyhow::Result<T>) -> T {
    for attempt in 0..50 {
        match f() {
            Ok(v) => return v,
            Err(_) if attempt < 49 => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => panic!("operation failed after lock retries: {e}"),
        }
    }
    unreachable!()
}

#[test]
fn config_roundtrip_and_gui_settings() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let cfg = hyprrecal_desktop_native::adapters::config_store::load_or_default(
        &path,
        &hyprrecal_desktop_native::daemon::providers::EmbeddedCatalog,
    )
    .unwrap();
    assert_eq!(cfg.capture.interval_secs, 90);
    assert_eq!(cfg.gui_settings.timeline_days, 7);

    let json = fs::read_to_string(&path).unwrap();
    assert!(json.contains("\"gui_settings\""));
    assert!(json.contains("capture_interval_quick_presets"));

    let mut gui = cfg.gui_settings.clone();
    gui.theme = "dark".to_string();
    gui.capture_interval_quick_presets = vec![15, 30];
    let mut updated = cfg;
    updated.gui_settings = gui;
    hyprrecal_desktop_native::adapters::config_store::save(&updated, &path).unwrap();
    let reloaded = hyprrecal_desktop_native::adapters::config_store::load(
        &path,
        &hyprrecal_desktop_native::daemon::providers::EmbeddedCatalog,
    )
    .unwrap();
    assert_eq!(reloaded.gui_settings.theme, "dark");
    assert_eq!(
        reloaded.gui_settings.capture_interval_quick_presets,
        vec![15, 30]
    );
}

#[test]
fn invalid_config_is_rejected() {
    let mut cfg = hyprrecal_desktop_native::daemon::config::Config::default();
    cfg.capture.interval_secs = 0;
    assert!(cfg.validate().is_err());
    cfg.capture.interval_secs = 90;
    cfg.diff.algorithm = "bogus".into();
    assert!(cfg.validate().is_err());
    cfg.diff.algorithm = "xor".into();
    cfg.privacy.retention_days = 0;
    assert!(cfg.validate().is_err());
}

#[test]
fn skip_rules_match_video_and_allow_override() {
    let cfg = hyprrecal_desktop_native::daemon::config::Config::default();
    let focus = hyprrecal_desktop_native::daemon::focus::FocusInfo {
        class: "mpv".into(),
        title: "movie.mkv".into(),
        fullscreen: false,
        ..Default::default()
    };
    let inference = hyprrecal_desktop_native::adapters::hyprland::FocusInference::new(
        &cfg,
        Arc::new(FixedClock(0)),
    )
    .unwrap();
    let decision = inference.evaluate_phase(
        &focus,
        hyprrecal_desktop_native::daemon::focus::SkipPhase::Capture,
    );
    assert!(decision.skipped);
    assert!(decision.reason.contains("video"));

    let mut allow_cfg = cfg.clone();
    allow_cfg
        .privacy
        .allow_rules
        .push(hyprrecal_desktop_native::daemon::config::SkipRule {
            id: "allow-mpv".into(),
            class_regex: Some("^mpv$".into()),
            skip_capture: false,
            skip_ocr: false,
            skip_embedding: false,
            skip_llm: false,
            reason: "user approved".into(),
            ..Default::default()
        });
    let inference = hyprrecal_desktop_native::adapters::hyprland::FocusInference::new(
        &allow_cfg,
        Arc::new(FixedClock(0)),
    )
    .unwrap();
    let decision = inference.evaluate_phase(
        &focus,
        hyprrecal_desktop_native::daemon::focus::SkipPhase::Capture,
    );
    assert!(!decision.skipped);
}

#[tokio::test]
async fn capture_is_skipped_when_focus_is_unavailable() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("db");
    let store = Arc::new(Store::open(&db_path).unwrap());
    store.init().await.unwrap();

    let cfg = Config::default();
    assert!(cfg.privacy.require_focus);
    // An unusable socket is injected through the focus adapter instead of
    // mutating process environment variables: live-socket discovery would
    // otherwise follow this machine's running compositor and make the test
    // depend on the developer's desktop state.
    let mut deps = test_deps(&dir.path().join("data"));
    let unavailable = dir.path().join("missing.sock");
    let mut inference =
        hyprrecal_desktop_native::adapters::hyprland::FocusInference::new(&cfg, deps.clock.clone())
            .unwrap();
    inference.set_socket_env(hyprrecal_desktop_native::adapters::hyprland::SocketEnv {
        socket_override: Some(unavailable.display().to_string()),
        ..Default::default()
    });
    deps.focus = Some(Arc::new(inference));

    let (config_tx, _config_rx) = tokio::sync::watch::channel(cfg.clone());
    let mut pipeline = Pipeline::new(cfg, deps, store.clone(), config_tx).unwrap();
    pipeline.capture_once().await.unwrap();
    pipeline.shutdown().await.unwrap();
    store.close().await.unwrap();

    let rows = retry_while_locked(|| query::query_logs(&db_path, None, None, None, 100));
    assert!(rows.iter().any(|r| r["event_type"] == "focus_unavailable"));
    assert!(rows.iter().any(|r| r["event_type"] == "capture_skipped"));
    // Privacy fail-closed: no frame was captured or stored.
    assert!(!rows.iter().any(|r| r["event_type"] == "frame"));
}

#[test]
fn parse_hyprland_window_output() {
    let raw = "Window 55d09693ab00 -> hyprrecal:\n\tmapped: 1\n\tclass: dev.zed.Zed\n\ttitle: hyprrecal\n\tworkspace: 1 (1)\n\tmonitor: 0\n\tpid: 614789\n\tfullscreen: 0\n\txwayland: 0\n\tat: -10,20\n\tsize: 800,600\n";
    let info = hyprrecal_desktop_native::daemon::focus::parse_active_window(raw).unwrap();
    assert_eq!(info.class, "dev.zed.Zed");
    assert_eq!(info.workspace_id, 1);
    assert_eq!(info.pid, 614789);
    assert_eq!(info.app_key(), "zed");
    assert!(!info.fullscreen);
    let region = info.capture_region().unwrap();
    assert_eq!(
        (region.x, region.y, region.width, region.height),
        (-10, 20, 800, 600)
    );
    assert!(
        hyprrecal_desktop_native::daemon::focus::FocusInfo::default()
            .capture_region()
            .is_none()
    );
}

#[tokio::test]
async fn leveldb_logs_are_time_backed_and_ordered() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("db");
    let last_seq = {
        let store = hyprrecal_desktop_native::adapters::store::Store::open(&path).unwrap();
        store.init().await.unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let seq1 = store
            .append("focus_observation", now, &serde_json::json!({"class":"a"}))
            .await
            .unwrap();
        let seq2 = store
            .append("frame", now, &serde_json::json!({"sha":"x"}))
            .await
            .unwrap();
        let seq3 = store
            .append_now("diff_result", &serde_json::json!({"idle":true}))
            .await
            .unwrap();
        assert!(seq1 < seq2 && seq2 < seq3);
        // Release the LevelDB lock before reopening the same path, otherwise
        // the reopen races with the background task and fails intermittently.
        store.close().await.unwrap();
        seq3
    };
    // Reopen and confirm sequence continuity.
    let reopened =
        retry_while_locked(|| hyprrecal_desktop_native::adapters::store::Store::open(&path));
    {
        reopened.init().await.unwrap();
        let seq = reopened
            .append_now("daemon_stop", &serde_json::json!({"ok":true}))
            .await
            .unwrap();
        assert!(seq > last_seq);
        reopened.close().await.unwrap();
    };
}

#[tokio::test]
async fn retention_prune_removes_only_old_log_events() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("db");
    let store = Arc::new(Store::open(&db_path).unwrap());
    store.init().await.unwrap();

    let now = chrono::Utc::now().timestamp_millis();
    let old = now - 40 * 86_400_000;
    store
        .append("capture_run", old, &serde_json::json!({"id": "old"}))
        .await
        .unwrap();
    store
        .append_now("capture_run", &serde_json::json!({"id": "new"}))
        .await
        .unwrap();
    let deleted = store.prune_before(now - 30 * 86_400_000).await.unwrap();
    assert_eq!(deleted, 1);
    let tail = store.recent_events(10).await;
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0]["payload"]["id"], "new");
    let last_seq = store
        .append_now("daemon_stop", &serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(last_seq, 3);
    store.close().await.unwrap();

    let rows = retry_while_locked(|| query::query_logs(&db_path, None, None, None, 100));
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["payload"]["id"] != "old"));
    assert!(rows.iter().any(|row| row["payload"]["id"] == "new"));

    // Deleted records stay gone after reopen, and the sequence continues.
    let reopened = retry_while_locked(|| Store::open(&db_path));
    reopened.init().await.unwrap();
    let seq = reopened
        .append_now("daemon_start", &serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(seq, 4);
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn tail_query_keeps_only_the_newest_events() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("db");
    let store = Arc::new(Store::open(&db_path).unwrap());
    store.init().await.unwrap();
    let base = chrono::Utc::now().timestamp_millis();
    for n in 0..5_i64 {
        store
            .append("capture_run", base + n, &serde_json::json!({"n": n}))
            .await
            .unwrap();
    }
    store.close().await.unwrap();

    let tail = retry_while_locked(|| query::query_logs_tail(&db_path, None, 3));
    assert_eq!(tail.len(), 3);
    assert_eq!(tail[0]["payload"]["n"], 2);
    assert_eq!(tail[2]["payload"]["n"], 4);

    let bounded = retry_while_locked(|| query::query_logs_tail(&db_path, None, 2));
    assert_eq!(bounded.len(), 2);
    assert_eq!(bounded[0]["payload"]["n"], 3);
}
