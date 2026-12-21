#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Headless UI tests: the real root component, mounted with the engine.
//!
//! Each test gets an isolated config/data directory so it never reads or
//! writes the user's profile, and never starts the embedded daemon. The
//! environment is process-global, so a lock keeps tests from racing.

#![cfg(feature = "gui")]

use hyprrecal_desktop_native::App;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn isolate(name: &str) -> (MutexGuard<'static, ()>, PathBuf) {
    let guard = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    let dir =
        std::env::temp_dir().join(format!("hyprrecal-nsh-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: the lock is held for the whole test, so no other test reads or
    // writes the environment while the app resolves its paths.
    unsafe {
        std::env::set_var("HYPRRECAL_CONFIG", dir.join("config.json"));
        std::env::set_var("HYPRRECAL_DATA_DIR", dir.join("data"));
        std::env::set_var("HYPRRECAL_NO_EMBEDDED_DAEMON", "1");
    }
    (guard, dir)
}

fn start(name: &str) -> (Headless, MutexGuard<'static, ()>) {
    let (guard, _dir) = isolate(name);
    let app =
        Headless::start(EngineConfig::new(Root::of::<App>())).expect("the app mounts headless");
    (app, guard)
}

#[test]
fn every_page_renders_and_navigates() {
    let (mut app, _guard) = start("pages");
    app.wait_for("HyprRecal").unwrap();
    // Timeline is the default landing page.
    app.wait_for("Screenshot stage").unwrap();
    app.wait_for("Last 24 hours").unwrap();
    app.wait_for("No capture run in this block").unwrap();

    app.press("Dashboard").unwrap();
    app.wait_for("Captures today").unwrap();

    app.press("Projects").unwrap();
    app.wait_for("Inferred projects").unwrap();
    app.press("Tracking rules").unwrap();
    app.wait_for("Project tracking settings").unwrap();
    app.wait_for("Predefined rules").unwrap();
    app.press("Inferred projects").unwrap();
    app.wait_for("All").unwrap();

    app.press("Summaries").unwrap();
    app.wait_for("Summary events").unwrap();
    app.press("Memory insights").unwrap();
    app.wait_for("Search memory insights").unwrap();
    app.press("Summary schedule").unwrap();
    app.wait_for("Summary settings").unwrap();
    app.press("Summary events").unwrap();

    app.press("Copilot").unwrap();
    app.wait_for("Conversation").unwrap();
    app.wait_for("Conversations").unwrap();
    app.press("Notes").unwrap();
    app.wait_for("Editor").unwrap();
    app.wait_for("New note").unwrap();

    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    app.wait_for("Change detection").unwrap();
    app.wait_for("Save config").unwrap();
    app.press("Models & runtime").unwrap();
    app.wait_for("Local runtime").unwrap();
    app.press("Automations").unwrap();
    app.wait_for("Automation owners").unwrap();
    app.press("Integrations").unwrap();
    app.wait_for("Database").unwrap();
    app.press("Desktop & daemon").unwrap();
    app.wait_for("Desktop settings").unwrap();
    app.wait_for("Daemon & diagnostics").unwrap();

    app.press("Privacy / Data").unwrap();
    app.wait_for("Privacy settings").unwrap();
    app.wait_for("Retention mode").unwrap();
    app.press("Skip audit").unwrap();
    app.wait_for("Skip audit (recent events)").unwrap();
    app.press("Local data").unwrap();
    app.wait_for("Export snapshot").unwrap();
    app.wait_for("Data directory").unwrap();
    assert_no_raw_dumps(&app);
}

fn screen_blob(app: &Headless) -> String {
    app.screen()
        .texts()
        .into_iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_no_raw_dumps(app: &Headless) {
    let blob = screen_blob(app);
    assert!(
        !blob.contains("{\""),
        "screen must not render raw JSON objects:\n{blob}"
    );
    for marker in [
        "\"event_type\"",
        "\"payload\"",
        "\"changed_pixels\"",
        "\"retention_mode\"",
        "\"skip_title_patterns\"",
        "\"project_tracking\"",
        "\"tool_calls\"",
    ] {
        assert!(
            !blob.contains(marker),
            "screen must not dump raw key {marker}:\n{blob}"
        );
    }
}

/// The LevelDB `close` response is sent just before the writer thread drops
/// its handle, so wait until the lock is actually released before the app
/// snapshot opens the same log in-process.
fn wait_until_log_readable(path: &std::path::Path) {
    for _ in 0..200 {
        if hyprrecal_desktop_native::daemon::query::query_logs_tail(path, None, 10).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("leveldb log at {} never became readable", path.display());
}

#[test]
fn notes_roundtrip_through_the_local_store() {
    let (mut app, _guard) = start("notes");
    app.wait_for("HyprRecal").unwrap();
    app.press("Copilot").unwrap();
    app.wait_for("Conversation").unwrap();
    app.press("Notes").unwrap();
    app.wait_for("New note").unwrap();
    app.press("New note").unwrap();
    // The draft is empty; saving creates a note named "Untitled note".
    app.press("Save note").unwrap();
    app.wait_for("Note saved.").unwrap();
    app.wait_for("Untitled note").unwrap();
}

/// Seed a real LevelDB log, a manifest, a crop, OCR text and a description
/// for a cropped-diff run, then check that the stage maps the changed region
/// on the original frame geometry without showing a separate crop image or
/// an enlarge control.
#[test]
fn timeline_shows_a_capture_run_and_its_crops() {
    use hyprrecal_desktop_native::daemon::{
        diff::{DiffAlgorithm, DiffStats, Rect},
        focus::{FocusInfo, WindowContext},
        records::{
            CaptureManifest, MANIFEST_EVENT, MANIFEST_SCHEMA_VERSION, ManifestCrop, OriginalImage,
        },
    };
    use nsh_core::platform::{Idiom, Os};
    use nsh_engine::{Clock, ColorScheme, Environment, Points, Size};
    use std::time::Duration;

    let (_guard, dir) = isolate("timeline");
    let data = dir.join("data");
    std::fs::create_dir_all(data.join("leveldb")).unwrap();
    let crop_dir = data.join("crops").join("run-test-1");
    std::fs::create_dir_all(&crop_dir).unwrap();
    // A valid 1×1 transparent PNG.
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x38,
        0xa1, 0x61, 0xf3, 0x1f, 0x00, 0x05, 0x14, 0x02, 0x2c, 0x1d, 0x50, 0x4f, 0x04, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let crop_path = crop_dir.join("0001.png");
    std::fs::write(&crop_path, PNG_1X1).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let captured = iso_ms(now);
    let region = Rect {
        x: 320,
        y: 240,
        width: 480,
        height: 270,
    };
    let manifest = CaptureManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        run_id: "run-test-1".into(),
        captured_at: captured.clone(),
        trigger: "interval".into(),
        focus: FocusInfo {
            class: "dev.hyprrecal".into(),
            title: "HyprRecal Docs".into(),
            workspace_id: 1,
            workspace_name: "1".into(),
            ..Default::default()
        },
        window: WindowContext {
            process: Some("nsh-app-hyprrec".into()),
            browser_tab: Some("https://nsh.dev/docs".into()),
            terminal_child: None,
            terminal_cwd: None,
        },
        original: OriginalImage {
            width: 1920,
            height: 1080,
            sha256: "frame-sha".into(),
            bytes: 2048,
            stored: false,
            path: None,
            retention_mode: "cropped_diff".into(),
        },
        crops: vec![ManifestCrop {
            region: region.clone(),
            path: crop_path.display().to_string(),
            sha256: "crop-sha".into(),
            bytes: PNG_1X1.len(),
        }],
        diff: DiffStats {
            algorithm: DiffAlgorithm::AbsDiff,
            width: 1920,
            height: 1080,
            threshold: 20,
            changed_pixels: 128,
            changed_ratio: 0.01,
            components: 1,
            is_idle: false,
            regions: vec![region.clone()],
            computed_at: captured.clone(),
        },
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let store =
            hyprrecal_desktop_native::adapters::store::Store::open(&data.join("leveldb")).unwrap();
        store.init().await.unwrap();
        store
            .append("daemon_start", now, &serde_json::json!({ "pid": 1 }))
            .await
            .unwrap();
        store
            .append(
                MANIFEST_EVENT,
                now,
                &serde_json::to_value(&manifest).unwrap(),
            )
            .await
            .unwrap();
        store
            .append(
                "ocr_result",
                now + 100,
                &serde_json::json!({
                    "run_id": "run-test-1",
                    "text": "fn main() { draw(); }",
                    "confidence": 0.88,
                    "language": "eng",
                    "region": { "x": 320, "y": 240, "width": 480, "height": 270 },
                }),
            )
            .await
            .unwrap();
        store
            .append(
                "capture_run",
                now + 200,
                &serde_json::json!({
                    "run_id": "run-test-1",
                    "status": "changed",
                    "started_at": captured,
                    "diff": {
                        "changed_pixels": 12,
                        "changed_ratio": 0.01,
                        "regions": 1,
                    },
                }),
            )
            .await
            .unwrap();
        store.flush().await.unwrap();
        store.close().await.unwrap();
    });
    drop(rt);
    wait_until_log_readable(&data.join("leveldb"));
    std::fs::write(
        data.join("capture_descriptions.json"),
        serde_json::json!({
            "run-test-1": {
                "runId": "run-test-1",
                "description": "Edited an editor buffer.",
                "source": "user",
                "updatedAt": "2026-01-01T00:00:00Z"
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut config = EngineConfig::new(Root::of::<App>());
    config.clock = Clock::manual(std::time::SystemTime::now());
    config.viewport = Size::new(Points(1200.0), Points(780.0));
    config.environment = Environment {
        os: Os::Linux,
        idiom: Idiom::Desktop,
        color_scheme: ColorScheme::Light,
        ..Environment::default()
    };
    let mut app = Headless::start(config).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Timeline").unwrap();
    app.wait_for("Screenshot stage").unwrap();
    app.wait_for("run-test-1").unwrap();
    // Cropped-diff runs keep only changed regions. The stage maps the region
    // on the original frame geometry; it does not show the crop as an image.
    app.wait_for("Frame not retained").unwrap();
    app.wait_for("1920×1080").unwrap();
    app.wait_for("1 changed region").unwrap();
    app.wait_for(
        "Full screenshot was not retained: cropped_diff stores changed regions only. The stage maps the retained regions on the original frame; hover or focus a region for extracted text.",
    )
    .unwrap();
    assert!(
        app.screen()
            .layout("id:stage-frame-image")
            .unwrap()
            .is_none(),
        "a crop must not be presented as a separate frame image"
    );
    assert!(
        !app.screen()
            .matches("label:Enlarge full screenshot")
            .unwrap(),
        "there is no full screenshot to enlarge"
    );
    let canvas = app
        .screen()
        .layout("id:stage-canvas")
        .unwrap()
        .expect("stage canvas is laid out");
    assert!(
        canvas.bounds.size.width.0 > 10.0 && canvas.bounds.size.height.0 > 10.0,
        "stage canvas has a non-zero box: {:?}",
        canvas.bounds
    );
    assert!(
        !canvas.clipped,
        "stage canvas is not clipped: {:?}",
        canvas.bounds
    );
    let aspect = canvas.bounds.size.width.0 / canvas.bounds.size.height.0;
    assert!(
        (aspect - 16.0 / 9.0).abs() < 0.05,
        "stage canvas keeps the original 16:9 frame aspect: {aspect}"
    );
    let block = app
        .screen()
        .layout("id:stage-region-0")
        .unwrap()
        .expect("changed region block is laid out");
    let rel_x = block.bounds.origin.x.0 - canvas.bounds.origin.x.0;
    let rel_y = block.bounds.origin.y.0 - canvas.bounds.origin.y.0;
    let expected_x = canvas.bounds.size.width.0 * 320.0 / 1920.0;
    let expected_y = canvas.bounds.size.height.0 * 240.0 / 1080.0;
    let expected_w = canvas.bounds.size.width.0 * 480.0 / 1920.0;
    let expected_h = canvas.bounds.size.height.0 * 270.0 / 1080.0;
    assert!(
        (rel_x - expected_x).abs() < 2.5 && (rel_y - expected_y).abs() < 2.5,
        "region block sits at its mapped coordinates: {block:?} in {canvas:?}"
    );
    assert!(
        (block.bounds.size.width.0 - expected_w).abs() < 2.5
            && (block.bounds.size.height.0 - expected_h).abs() < 2.5,
        "region block has its mapped size: {block:?} in {canvas:?}"
    );
    assert!(
        !app.shows("Extracted text"),
        "region details stay hidden until hover or focus"
    );

    // Hovering the changed-region block blurs and darkens the background and
    // shows the region's extracted text and capture details.
    app.hover("id:stage-region-0").unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    app.wait_for("Extracted text").unwrap();
    app.wait_for("Region 1 of 1").unwrap();
    app.wait_for("480×270 at 320, 240").unwrap();
    app.wait_for("Crop retained").unwrap();
    app.wait_for("fn main() { draw(); }").unwrap();
    app.wait_for("OCR · 88% · eng").unwrap();
    app.wait_for("Details").unwrap();
    app.wait_for("HyprRecal Docs").unwrap();
    app.wait_for("dev.hyprrecal").unwrap();
    app.wait_for("interval · cropped_diff").unwrap();
    app.wait_for("1920×1080 · full frame not retained").unwrap();
    app.wait_for("1920×1080 · not retained").unwrap();
    let scrim = app
        .screen()
        .view_style("id:stage-scrim")
        .unwrap()
        .expect("stage scrim has a style");
    assert!(
        scrim.opacity > 0.3,
        "hovering a region darkens the stage background: {scrim:?}"
    );

    // Moving the pointer off the region closes the details and clears the
    // scrim.
    app.hover("text:Screenshot stage").unwrap();
    app.run_for(Duration::from_millis(160)).unwrap();
    app.wait_for_gone("Extracted text", Duration::from_secs(1))
        .unwrap();
    let scrim = app
        .screen()
        .view_style("id:stage-scrim")
        .unwrap()
        .expect("stage scrim has a style");
    assert!(
        scrim.opacity < 0.01,
        "the scrim clears when no region is active: {scrim:?}"
    );

    // The expandable activity section shows the selected block, saved
    // description and structured events.
    app.wait_for("Selected block").unwrap();
    app.wait_for("Selected run").unwrap();
    app.wait_for("Saved description").unwrap();
    app.wait_for("User").unwrap();
    app.wait_for("Edited an editor buffer.").unwrap();
    app.wait_for("Block events").unwrap();

    // The time bar stays at the bottom of the viewport while the activity
    // section is expanded at the default window size.
    let bar = app
        .screen()
        .layout("label:/Last 24 hours activity/")
        .unwrap()
        .unwrap();
    assert!(!bar.clipped, "the time bar is not clipped by the viewport");
    assert!(
        bar.bounds.origin.y.0 + bar.bounds.size.height.0 <= 780.0,
        "the time bar sits at the bottom of the viewport: {:?}",
        bar.bounds
    );

    // The activity section starts expanded and collapses through its
    // keyboard button.
    app.press("Activity").unwrap();
    app.wait_for_gone("Selected block", std::time::Duration::from_secs(5))
        .unwrap();
    app.press("Activity").unwrap();
    app.wait_for("Selected block").unwrap();

    // A draft edit survives the five-second snapshot refresh.
    let draft = "Edited a second time.";
    let description_field = "id:run-description";
    assert_eq!(
        app.screen().input_text(description_field).unwrap(),
        Some("Edited an editor buffer.")
    );
    app.clear(description_field).unwrap();
    app.type_text(description_field, draft).unwrap();
    app.run_for(std::time::Duration::from_secs(6)).unwrap();
    assert_eq!(
        app.screen().input_text(description_field).unwrap(),
        Some(draft)
    );
    app.press("Save description").unwrap();
    app.wait_for("Capture description saved.").unwrap();
    app.wait_for(draft).unwrap();

    assert_no_raw_dumps(&app);
}

/// Narrow windows reflow the shell, keep primary actions reachable, and
/// keep the Timeline stage, region panel, and time bar inside the viewport.
#[test]
fn compact_window_reflows_shell_and_timeline() {
    use hyprrecal_desktop_native::daemon::{
        diff::{DiffAlgorithm, DiffStats, Rect},
        focus::{FocusInfo, WindowContext},
        records::{
            CaptureManifest, MANIFEST_EVENT, MANIFEST_SCHEMA_VERSION, ManifestCrop, OriginalImage,
        },
    };
    use nsh_core::platform::{Idiom, Os};
    use nsh_engine::{Clock, ColorScheme, Environment, Points, Size};
    use std::time::{Duration, SystemTime};

    let (_guard, dir) = isolate("compact-window");
    let data = dir.join("data");
    std::fs::create_dir_all(data.join("leveldb")).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let captured = iso_ms(now);
    let region = Rect {
        x: 320,
        y: 240,
        width: 480,
        height: 270,
    };
    let manifest = CaptureManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        run_id: "run-compact".into(),
        captured_at: captured.clone(),
        trigger: "interval".into(),
        focus: FocusInfo {
            class: "dev.hyprrecal".into(),
            title: "HyprRecal".into(),
            workspace_id: 2,
            workspace_name: "2".into(),
            ..Default::default()
        },
        window: WindowContext::default(),
        original: OriginalImage {
            width: 1920,
            height: 1080,
            sha256: "frame-sha".into(),
            bytes: 2048,
            stored: false,
            path: None,
            retention_mode: "cropped_diff".into(),
        },
        crops: vec![ManifestCrop {
            region: region.clone(),
            path: "/tmp/run-compact-000.png".into(),
            sha256: "crop-sha".into(),
            bytes: 1024,
        }],
        diff: DiffStats {
            algorithm: DiffAlgorithm::AbsDiff,
            width: 1920,
            height: 1080,
            threshold: 20,
            changed_pixels: 128,
            changed_ratio: 0.01,
            components: 1,
            is_idle: false,
            regions: vec![region],
            computed_at: captured.clone(),
        },
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let store =
            hyprrecal_desktop_native::adapters::store::Store::open(&data.join("leveldb")).unwrap();
        store.init().await.unwrap();
        store
            .append("daemon_start", now, &serde_json::json!({ "pid": 1 }))
            .await
            .unwrap();
        store
            .append(
                MANIFEST_EVENT,
                now,
                &serde_json::to_value(&manifest).unwrap(),
            )
            .await
            .unwrap();
        store
            .append(
                "capture_run",
                now + 200,
                &serde_json::json!({
                    "run_id": "run-compact",
                    "status": "changed",
                    "started_at": captured,
                    "diff": {
                        "changed_pixels": 128,
                        "changed_ratio": 0.01,
                        "regions": 1,
                    },
                }),
            )
            .await
            .unwrap();
        store.flush().await.unwrap();
        store.close().await.unwrap();
    });
    drop(rt);
    wait_until_log_readable(&data.join("leveldb"));

    let mut config = EngineConfig::new(Root::of::<App>());
    config.clock = Clock::manual(SystemTime::now());
    config.viewport = Size::new(Points(1200.0), Points(780.0));
    config.environment = Environment {
        os: Os::Linux,
        idiom: Idiom::Desktop,
        color_scheme: ColorScheme::Light,
        ..Environment::default()
    };
    let mut app = Headless::start(config).unwrap();
    app.wait_for("HyprRecal").unwrap();
    let wide_sidebar = app.screen().layout("id:sidebar").unwrap().unwrap();
    assert!(
        !wide_sidebar.hidden && wide_sidebar.bounds.size.width.0 >= 200.0,
        "the sidebar shows at desktop width: {wide_sidebar:?}"
    );

    // Resize to the narrow tiled width that previously clipped the page.
    app.set_viewport(Size::new(Points(360.0), Points(640.0)))
        .unwrap();
    app.wait_for("Start daemon").unwrap();
    app.wait_for("Refresh").unwrap();
    let narrow_sidebar = app.screen().layout("id:sidebar").unwrap();
    assert!(
        narrow_sidebar
            .as_ref()
            .is_none_or(|sidebar| sidebar.hidden || sidebar.bounds.size.width.0 < 1.0),
        "the fixed sidebar collapses below the breakpoint: {narrow_sidebar:?}"
    );
    let compact_header = app
        .screen()
        .layout("id:compact-header")
        .unwrap()
        .expect("compact navigation header shows");
    assert!(
        !compact_header.hidden && compact_header.bounds.size.width.0 <= 360.0,
        "compact navigation fits the window: {compact_header:?}"
    );
    let main = app.screen().layout("id:main-content").unwrap().unwrap();
    assert!(
        main.bounds.size.width.0 <= 360.5 && !main.clipped,
        "main content fits the window: {main:?}"
    );
    for action in ["Start daemon", "Refresh"] {
        let control = app
            .screen()
            .layout(&format!("text:{action}"))
            .unwrap()
            .unwrap_or_else(|| panic!("{action} is reachable at narrow width"));
        assert!(
            !control.clipped && control.bounds.origin.x.0 + control.bounds.size.width.0 <= 360.5,
            "{action} stays inside the viewport: {control:?}"
        );
    }

    app.press("Timeline").unwrap();
    app.wait_for("Screenshot stage").unwrap();
    app.wait_for("run-compact").unwrap();
    let canvas = app
        .screen()
        .layout("id:stage-canvas")
        .unwrap()
        .expect("stage canvas is laid out at narrow width");
    assert!(
        !canvas.clipped
            && canvas.bounds.size.width.0 > 100.0
            && canvas.bounds.origin.x.0 >= 0.0
            && canvas.bounds.origin.x.0 + canvas.bounds.size.width.0 <= 360.5,
        "stage canvas stays inside the narrow viewport: {canvas:?}"
    );
    let narrow_canvas_width = canvas.bounds.size.width.0;
    let wrapper = app
        .screen()
        .layout("id:stage-wrapper")
        .unwrap()
        .expect("stage wrapper is laid out at narrow width");
    assert!(
        canvas.bounds.origin.x.0 >= wrapper.bounds.origin.x.0 - 0.5
            && canvas.bounds.origin.y.0 >= wrapper.bounds.origin.y.0 - 0.5
            && canvas.bounds.origin.x.0 + canvas.bounds.size.width.0
                <= wrapper.bounds.origin.x.0 + wrapper.bounds.size.width.0 + 0.5
            && canvas.bounds.origin.y.0 + canvas.bounds.size.height.0
                <= wrapper.bounds.origin.y.0 + wrapper.bounds.size.height.0 + 0.5,
        "stage canvas fits inside its wrapper: canvas={:?}, wrapper={:?}",
        canvas.bounds,
        wrapper.bounds
    );
    let block = app
        .screen()
        .layout("id:stage-region-0")
        .unwrap()
        .expect("changed region is mapped at narrow width");
    assert!(!block.clipped, "region block is not clipped: {block:?}");
    app.hover("id:stage-region-0").unwrap();
    app.run_for(Duration::from_millis(200)).unwrap();
    app.wait_for("Extracted text").unwrap();
    let panel = app
        .screen()
        .layout("id:stage-region-panel")
        .unwrap()
        .expect("region panel is laid out");
    assert!(
        !panel.clipped
            && panel.bounds.origin.x.0 >= 0.0
            && panel.bounds.origin.x.0 + panel.bounds.size.width.0 <= 360.5,
        "region panel fits the narrow viewport: {panel:?}"
    );
    let bar = app
        .screen()
        .layout("label:/Last 24 hours activity/")
        .unwrap()
        .unwrap();
    assert!(
        !bar.clipped && bar.bounds.origin.y.0 + bar.bounds.size.height.0 <= 640.5,
        "the time bar stays visible at narrow width: {bar:?}"
    );

    // Every page lays out inside the narrow viewport without horizontal
    // overflow outside scroll regions.
    app.press("Dashboard").unwrap();
    app.wait_for("Captures today").unwrap();
    for page in [
        "Dashboard",
        "Projects",
        "Summaries",
        "Copilot",
        "Settings",
        "Privacy / Data",
        "Timeline",
    ] {
        app.press(page).unwrap();
        app.run_for(Duration::from_millis(80)).unwrap();
        let nodes = app.screen().layout_nodes();
        let by_id: std::collections::HashMap<_, _> =
            nodes.iter().map(|node| (node.id, node)).collect();
        for node in &nodes {
            if node.hidden {
                continue;
            }
            if let Some(text) = &node.text {
                let b = text.content;
                if b.origin.x.0 < -0.5 || b.origin.x.0 + b.size.width.0 > 360.5 {
                    // Text inside a horizontal scroll region (the compact
                    // navigation or a data table) may extend past the
                    // viewport by design.
                    let mut parent = node.parent;
                    let mut scrollable = false;
                    while let Some(ancestor) = by_id.get(&parent) {
                        if ancestor.scroll.is_some() {
                            scrollable = true;
                            break;
                        }
                        if ancestor.parent == ancestor.id {
                            break;
                        }
                        parent = ancestor.parent;
                    }
                    assert!(
                        scrollable,
                        "page {page} text {:?} overflows the viewport without a scroll region: {:?}",
                        text.text, b
                    );
                }
            }
        }
    }

    // A short window keeps the compact time bar pinned and scrolls the stage
    // instead of collapsing the screenshot stage or clipping the bar.
    app.set_viewport(Size::new(Points(360.0), Points(360.0)))
        .unwrap();
    app.run_for(Duration::from_millis(300)).unwrap();
    let short_bar = app
        .screen()
        .layout("label:/Last 24 hours activity/")
        .unwrap()
        .unwrap();
    assert!(
        !short_bar.clipped
            && short_bar.bounds.origin.y.0 >= 0.0
            && short_bar.bounds.origin.y.0 + short_bar.bounds.size.height.0 <= 360.5,
        "the time bar stays visible in a short window: {short_bar:?}"
    );
    let short_bar_card = app
        .screen()
        .layout("id:time-bar-card")
        .unwrap()
        .expect("compact time bar card is laid out");
    assert!(
        !short_bar_card.clipped && short_bar_card.bounds.size.height.0 <= 110.0,
        "the compact time bar stays short: {short_bar_card:?}"
    );
    let short_canvas = app
        .screen()
        .layout("id:stage-canvas")
        .unwrap()
        .expect("stage canvas stays laid out in a short window");
    assert!(
        short_canvas.bounds.size.width.0 > 40.0 && short_canvas.bounds.size.height.0 > 40.0,
        "the stage canvas keeps a usable size in a short window: {short_canvas:?}"
    );
    let nodes = app.screen().layout_nodes();
    let by_id: std::collections::HashMap<_, _> = nodes.iter().map(|node| (node.id, node)).collect();
    let wrapper = nodes
        .iter()
        .find(|node| node.test_id.as_deref() == Some("stage-wrapper"))
        .expect("stage wrapper is laid out in a short window");
    let mut parent = wrapper.parent;
    let mut scrollable = false;
    while let Some(ancestor) = by_id.get(&parent) {
        if ancestor.scroll.is_some() {
            scrollable = true;
            break;
        }
        if ancestor.parent == ancestor.id {
            break;
        }
        parent = ancestor.parent;
    }
    assert!(
        scrollable,
        "a short window scrolls the stage instead of clipping it"
    );

    // A wide but short window (800x500) is the range that used to overflow:
    // the activity section starts expanded at this width, so the stage must
    // scroll while the time bar stays pinned and visible.
    app.set_viewport(Size::new(Points(800.0), Points(500.0)))
        .unwrap();
    app.run_for(Duration::from_millis(300)).unwrap();
    let mid_bar = app
        .screen()
        .layout("label:/Last 24 hours activity/")
        .unwrap()
        .unwrap();
    assert!(
        !mid_bar.clipped && mid_bar.bounds.origin.y.0 + mid_bar.bounds.size.height.0 <= 500.5,
        "the time bar stays visible in a wide short window: {mid_bar:?}"
    );
    let mid_canvas = app
        .screen()
        .layout("id:stage-canvas")
        .unwrap()
        .expect("stage canvas stays laid out in a wide short window");
    assert!(
        mid_canvas.bounds.size.width.0 > 40.0 && mid_canvas.bounds.size.height.0 > 40.0,
        "the stage keeps a usable size in a wide short window: {mid_canvas:?}"
    );

    // Resizing back restores the sidebar, hides the compact header, and
    // refits the Timeline stage to the wider canvas area.
    app.set_viewport(Size::new(Points(1400.0), Points(1000.0)))
        .unwrap();
    app.run_for(Duration::from_millis(300)).unwrap();
    let wide_canvas = app
        .screen()
        .layout("id:stage-canvas")
        .unwrap()
        .expect("stage canvas stays laid out after widening");
    assert!(
        wide_canvas.bounds.size.width.0 > narrow_canvas_width + 40.0,
        "the Timeline stage refits after widening: narrow={narrow_canvas_width}, wide={:?}",
        wide_canvas.bounds
    );
    let wide_sidebar = app.screen().layout("id:sidebar").unwrap().unwrap();
    assert!(
        !wide_sidebar.hidden && wide_sidebar.bounds.size.width.0 >= 200.0,
        "the sidebar returns after widening: {wide_sidebar:?}"
    );
    let compact_header = app.screen().layout("id:compact-header").unwrap();
    assert!(
        compact_header
            .as_ref()
            .is_none_or(|header| header.hidden || header.bounds.size.height.0 < 1.0),
        "compact navigation hides after widening: {compact_header:?}"
    );
    assert_no_raw_dumps(&app);
}

/// Seed a full-frame capture with joined OCR text and metadata, then check
/// that the stage shows the screenshot with a changed-region overlay block
/// and that hover or focus on the block blurs the background and reveals the
/// extracted text and other details.
#[test]
fn timeline_shows_full_frame_with_ocr_and_details_on_hover() {
    use hyprrecal_desktop_native::daemon::{
        diff::{DiffAlgorithm, DiffStats, Rect},
        focus::{FocusInfo, WindowContext},
        records::{
            CaptureManifest, MANIFEST_EVENT, MANIFEST_SCHEMA_VERSION, ManifestCrop, OriginalImage,
        },
    };
    use nsh_core::platform::{Idiom, Os};
    use nsh_engine::{Clock, ColorScheme, Environment, Points, Size};
    use std::time::{Duration, SystemTime};

    let (_guard, dir) = isolate("timeline-frame");
    let data = dir.join("data");
    std::fs::create_dir_all(data.join("leveldb")).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let captured = iso_ms(now);
    // A valid 1×1 transparent PNG.
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x38,
        0xa1, 0x61, 0xf3, 0x1f, 0x00, 0x05, 0x14, 0x02, 0x2c, 0x1d, 0x50, 0x4f, 0x04, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let frames_dir = data.join("frames");
    let crop_dir = data.join("crops").join("run-full");
    std::fs::create_dir_all(&frames_dir).unwrap();
    std::fs::create_dir_all(&crop_dir).unwrap();
    let frame_path = frames_dir.join("run-full.png");
    std::fs::write(&frame_path, PNG_1X1).unwrap();
    std::fs::write(crop_dir.join("000.png"), PNG_1X1).unwrap();
    let manifest = CaptureManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        run_id: "run-full".into(),
        captured_at: captured.clone(),
        trigger: "interval".into(),
        focus: FocusInfo {
            class: "dev.hyprrecal".into(),
            title: "HyprRecal Docs".into(),
            workspace_id: 1,
            workspace_name: "1".into(),
            ..Default::default()
        },
        window: WindowContext {
            process: Some("nsh-app-hyprrec".into()),
            browser_tab: Some("https://nsh.dev/docs".into()),
            terminal_child: None,
            terminal_cwd: None,
        },
        original: OriginalImage {
            width: 1920,
            height: 1080,
            sha256: "frame-sha".into(),
            bytes: 2048,
            stored: true,
            path: Some(frame_path.display().to_string()),
            retention_mode: "full_frame".into(),
        },
        crops: vec![ManifestCrop {
            region: Rect {
                x: 10,
                y: 20,
                width: 30,
                height: 40,
            },
            path: crop_dir.join("000.png").display().to_string(),
            sha256: "crop-sha".into(),
            bytes: 100,
        }],
        diff: DiffStats {
            algorithm: DiffAlgorithm::AbsDiff,
            width: 1920,
            height: 1080,
            threshold: 20,
            changed_pixels: 128,
            changed_ratio: 0.01,
            components: 1,
            is_idle: false,
            regions: vec![Rect {
                x: 10,
                y: 20,
                width: 30,
                height: 40,
            }],
            computed_at: captured.clone(),
        },
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let store =
            hyprrecal_desktop_native::adapters::store::Store::open(&data.join("leveldb")).unwrap();
        store.init().await.unwrap();
        store
            .append("daemon_start", now, &serde_json::json!({ "pid": 1 }))
            .await
            .unwrap();
        store
            .append(
                MANIFEST_EVENT,
                now,
                &serde_json::to_value(&manifest).unwrap(),
            )
            .await
            .unwrap();
        store
            .append(
                "ocr_result",
                now + 100,
                &serde_json::json!({
                    "run_id": "run-full",
                    "text": "Ship the timeline details.",
                    "confidence": 0.92,
                    "language": "eng",
                    "region": { "x": 10, "y": 20, "width": 30, "height": 40 },
                }),
            )
            .await
            .unwrap();
        store
            .append(
                "capture_run",
                now + 200,
                &serde_json::json!({
                    "run_id": "run-full",
                    "status": "changed",
                    "started_at": captured,
                    "diff": {
                        "changed_pixels": 128,
                        "changed_ratio": 0.01,
                        "regions": [],
                    },
                }),
            )
            .await
            .unwrap();
        store
            .append(
                "capture_processed",
                now + 300,
                &serde_json::json!({
                    "run_id": "run-full",
                    "started_at": captured,
                    "outcome": "processed",
                    "reason": null,
                }),
            )
            .await
            .unwrap();
        store.flush().await.unwrap();
        store.close().await.unwrap();
    });
    drop(rt);
    wait_until_log_readable(&data.join("leveldb"));

    let mut config = EngineConfig::new(Root::of::<App>());
    config.clock = Clock::manual(SystemTime::now());
    config.viewport = Size::new(Points(1280.0), Points(900.0));
    config.environment = Environment {
        color_scheme: ColorScheme::Light,
        os: Os::Linux,
        idiom: Idiom::Desktop,
        ..Environment::default()
    };
    let mut app = Headless::start(config).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Timeline").unwrap();
    app.wait_for("Screenshot stage").unwrap();
    app.wait_for("run-full").unwrap();
    app.wait_for("Full frame").unwrap();
    app.wait_for("1920×1080").unwrap();
    app.wait_for("0 KB").unwrap();
    app.wait_for("1 changed region").unwrap();
    assert!(
        !app.shows("Extracted text"),
        "details stay hidden until hover or focus"
    );
    let image = app
        .screen()
        .layout("id:stage-frame-image")
        .unwrap()
        .expect("stage frame image is laid out");
    assert!(
        image.bounds.size.width.0 > 10.0 && image.bounds.size.height.0 > 10.0,
        "stage image has a non-zero box: {:?}",
        image.bounds
    );
    let canvas = app
        .screen()
        .layout("id:stage-canvas")
        .unwrap()
        .expect("stage canvas is laid out");
    assert!(
        (canvas.bounds.size.width.0 - image.bounds.size.width.0).abs() < 2.5
            && (canvas.bounds.size.height.0 - image.bounds.size.height.0).abs() < 2.5,
        "the full screenshot fills the canvas: image={:?}, canvas={:?}",
        image.bounds,
        canvas.bounds
    );
    let block = app
        .screen()
        .layout("id:stage-region-0")
        .unwrap()
        .expect("changed region block is laid out");
    let rel_x = block.bounds.origin.x.0 - canvas.bounds.origin.x.0;
    let rel_y = block.bounds.origin.y.0 - canvas.bounds.origin.y.0;
    let expected_x = canvas.bounds.size.width.0 * 10.0 / 1920.0;
    let expected_y = canvas.bounds.size.height.0 * 20.0 / 1080.0;
    assert!(
        (rel_x - expected_x).abs() < 2.5 && (rel_y - expected_y).abs() < 2.5,
        "region block sits at its mapped coordinates: {block:?} in {canvas:?}"
    );
    assert!(
        block.bounds.size.width.0 > 8.0 && block.bounds.size.height.0 > 8.0,
        "changed region block has a clickable size: {:?}",
        block.bounds
    );

    // Hovering the region block blurs and darkens the screenshot and shows
    // the region's extracted text and run details.
    app.hover("id:stage-region-0").unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    app.wait_for("Extracted text").unwrap();
    app.wait_for("Region 1 of 1").unwrap();
    app.wait_for("30×40 at 10, 20").unwrap();
    app.wait_for("Crop retained").unwrap();
    app.wait_for("Ship the timeline details.").unwrap();
    app.wait_for("OCR · 92% · eng").unwrap();
    app.wait_for("Details").unwrap();
    app.wait_for("HyprRecal Docs").unwrap();
    app.wait_for("dev.hyprrecal").unwrap();
    app.wait_for("interval · full_frame").unwrap();
    app.wait_for("1920×1080 · full frame").unwrap();
    app.wait_for("1920×1080 · kept").unwrap();
    app.wait_for("128 px · 1.0% · 1 region").unwrap();
    let scrim = app
        .screen()
        .view_style("id:stage-scrim")
        .unwrap()
        .expect("stage scrim has a style");
    assert!(
        scrim.opacity > 0.3,
        "hovering a region darkens the stage background: {scrim:?}"
    );

    // Moving the pointer off the region closes the hover details and clears
    // the scrim.
    app.hover("text:Screenshot stage").unwrap();
    app.run_for(Duration::from_millis(160)).unwrap();
    app.wait_for_gone("Extracted text", Duration::from_secs(1))
        .unwrap();
    let scrim = app
        .screen()
        .view_style("id:stage-scrim")
        .unwrap()
        .expect("stage scrim has a style");
    assert!(
        scrim.opacity < 0.01,
        "the scrim clears when no region is active: {scrim:?}"
    );

    // Keyboard focus reaches the changed-region block and opens the same
    // extracted text and details without a pointer.
    let mut focused = false;
    for _ in 0..100 {
        app.press_key("tab").unwrap();
        if app.shows("Extracted text") {
            focused = true;
            break;
        }
    }
    assert!(
        focused,
        "Tab must reach the changed-region block and open its details"
    );
    app.wait_for("Ship the timeline details.").unwrap();
    app.wait_for("Region 1 of 1").unwrap();
    let focused_scrim = app
        .screen()
        .view_style("id:stage-scrim")
        .unwrap()
        .expect("stage scrim has a style");
    assert!(
        focused_scrim.opacity > 0.3,
        "focusing a region darkens the stage background: {focused_scrim:?}"
    );

    // The keyboard-opened panel is a real target: its scroll region is the
    // next tab stop, and the panel stays open while focus is inside it.
    app.press_key("tab").unwrap();
    app.wait_for("Use the arrow keys to scroll. Drag to select text.")
        .unwrap();
    app.wait_for("Region 1 of 1").unwrap();

    // The dedicated enlarge control opens the retained full screenshot.
    app.press("Enlarge full screenshot").unwrap();
    app.wait_for("Screenshot viewer").unwrap();
    app.wait_for("Enlarged full screenshot for capture run run-full")
        .unwrap();
    app.wait_for_gone("Extracted text", Duration::from_secs(1))
        .unwrap();
    app.press("Close").unwrap();
    app.wait_for_gone("Screenshot viewer", Duration::from_secs(5))
        .unwrap();
    assert_no_raw_dumps(&app);
}

/// A minimal OpenAI-compatible chat server: the first request answers with a
/// `read_note` tool call, every later one with a final text. Request bodies
/// are recorded so the test can assert the tool result was fed back.
fn mock_llm_server() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let header_end = loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break 0;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            if header_end == 0 {
                continue;
            }
            let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
            let length: usize = head
                .lines()
                .find_map(|line| {
                    let lower = line.to_lowercase();
                    lower
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().to_string())
                })
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            while raw.len() < header_end + length {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let body = String::from_utf8_lossy(&raw[header_end..]).to_string();
            let count = {
                let mut log = log.lock().unwrap();
                log.push(body);
                log.len()
            };
            let message = if count == 1 {
                serde_json::json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [{
                                "id": "call_1",
                                "type": "function",
                                "function": { "name": "read_note", "arguments": "{\"title\":\"Roadmap\"}" }
                            }]
                        }
                    }]
                })
            } else {
                serde_json::json!({
                    "choices": [{ "message": { "role": "assistant", "content": "I found your note." } }]
                })
            };
            let body = message.to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (format!("http://{addr}/v1/chat/completions"), requests)
}

/// A minimal chat endpoint that always answers HTTP 500.
fn mock_failing_llm_server() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = 0usize;
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }
            if header_end == 0 {
                continue;
            }
            let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
            let length: usize = head
                .lines()
                .find_map(|line| {
                    let lower = line.to_lowercase();
                    lower
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().to_string())
                })
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            while raw.len() < header_end + length {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let body = "upstream unavailable";
            let reply = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    format!("http://{addr}/v1/chat/completions")
}

/// A minimal chat endpoint that signals when a request arrives and waits
/// for release before answering, so a test can act while a turn is in flight.
fn mock_blocking_llm_server() -> (
    String,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = 0usize;
            loop {
                let Ok(n) = stream.read(&mut buf) else {
                    return;
                };
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }
            if header_end == 0 {
                continue;
            }
            let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
            let length: usize = head
                .lines()
                .find_map(|line| {
                    line.to_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|value| value.trim().parse().ok())
                })
                .unwrap_or(0);
            while raw.len() < header_end + length {
                let Ok(n) = stream.read(&mut buf) else {
                    return;
                };
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let _ = seen_tx.send(());
            let _ = release_rx.recv();
            let body = serde_json::json!({
                "choices": [{ "message": { "role": "assistant", "content": "Delayed answer." } }]
            })
            .to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (
        format!("http://{addr}/v1/chat/completions"),
        seen_rx,
        release_tx,
    )
}

/// The whole tool loop without credentials: mock LLM returns a tool call,
/// the app runs `read_note` locally, feeds the result back, gets a final
/// answer and persists the transcript.
#[test]
fn chat_runs_a_tool_call_and_persists_the_transcript() {
    let (_guard, dir) = isolate("chat-tools");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("notes.json"),
        serde_json::json!([{
            "id": "note_1",
            "title": "Roadmap",
            "content": "Ship v1",
            "projectId": null,
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "version": 1,
            "source": "test"
        }])
        .to_string(),
    )
    .unwrap();

    let (endpoint, requests) = mock_llm_server();
    let mut config = hyprrecal_desktop_native::daemon::config::Config::default();
    config.llm.endpoint = endpoint;
    config.llm.api_key_env = String::new();
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&config).unwrap(),
    )
    .unwrap();

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Copilot").unwrap();
    app.wait_for("Conversation").unwrap();
    app.type_text(
        "text:Ask about your screen memory",
        "what was I working on?",
    )
    .unwrap();
    app.press("Send").unwrap();

    if app.wait_for("I found your note.").is_err() {
        let texts = app.screen().texts();
        panic!(
            "no final answer; requests={:?}; screen={:?}",
            requests.lock().unwrap(),
            texts
        );
    }
    app.wait_for("Assistant · tool calls").unwrap();
    app.wait_for("Tool call").unwrap();
    app.wait_for("Tool result").unwrap();
    app.wait_for("Ship v1").unwrap();
    let blob = screen_blob(&app);
    assert!(
        blob.contains("Roadmap"),
        "tool arguments render as structured rows"
    );
    assert!(
        !blob.contains("{\"title\"") && !blob.contains("{\"id\""),
        "tool calls and results must not dump raw JSON:\n{blob}"
    );

    let requests = requests.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        2,
        "one round for the tool call, one for the answer"
    );
    assert!(
        requests[0].contains("\"role\":\"user\""),
        "first request has the user turn"
    );
    assert!(
        requests[1].contains("\"role\":\"tool\""),
        "second request carries the tool result back to the model"
    );
    assert!(
        requests[1].contains("Ship v1"),
        "the tool result is the note body"
    );

    // The transcript is persisted after the loop ends.
    let history = data.join("chat_history.json");
    for _ in 0..50 {
        if history.exists() {
            let saved = std::fs::read_to_string(&history).unwrap();
            if saved.contains("I found your note.") {
                assert!(saved.contains("read_note"));
                assert!(saved.contains("Ship v1"));
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("chat transcript was not persisted");
}

/// Seed real events in the shapes the daemon writes and check that the
/// projects, summaries and privacy pages project them into structured
/// components (badges, meters, tables) rather than raw JSON or text dumps.
#[test]
fn structured_pages_project_events_into_components() {
    let (_guard, dir) = isolate("structured");
    let data = dir.join("data");
    std::fs::create_dir_all(data.join("leveldb")).unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let store =
            hyprrecal_desktop_native::adapters::store::Store::open(&data.join("leveldb")).unwrap();
        store.init().await.unwrap();
        store
            .append_now(
                "project_inference",
                &serde_json::json!({
                    "timestamp": "2026-01-01T00:00:00Z",
                    "response": {
                        "name": "HyprRecal",
                        "confidence": 0.91,
                        "reason": "Editing the native timeline UI"
                    },
                    "confidence": 0.91,
                    "threshold": 0.72,
                    "accepted": true
                }),
            )
            .await
            .unwrap();
        store
            .append_now(
                "project_inference",
                &serde_json::json!({
                    "timestamp": "2026-01-01T01:00:00Z",
                    "response": {
                        "name": "Side Quest",
                        "confidence": 0.31,
                        "reason": "Brief window switch"
                    },
                    "confidence": 0.31,
                    "threshold": 0.72,
                    "accepted": false
                }),
            )
            .await
            .unwrap();
        store
            .append_now(
                "summary",
                &serde_json::json!({
                    "period": "hourly",
                    "starts_at": "2026-01-01T00:00:00Z",
                    "ends_at": "2026-01-01T01:00:00Z",
                    "content": { "summary": "Worked on the native timeline UI for an hour." },
                    "model": "gpt-4o-mini",
                    "token_usage": { "total_tokens": 321 }
                }),
            )
            .await
            .unwrap();
        store
            .append_now(
                "capture_skipped",
                &serde_json::json!({
                    "run_id": "run-skip-1",
                    "skips": [{ "skipped": true, "reason": "private browsing window" }]
                }),
            )
            .await
            .unwrap();
        store
            .append_now(
                "capture_skipped",
                &serde_json::json!({
                    "run_id": "run-skip-2",
                    "skips": [{ "skipped": true, "reason": "password manager" }]
                }),
            )
            .await
            .unwrap();
        store
            .append_now(
                "capture_skipped",
                &serde_json::json!({
                    "run_id": "run-skip-3",
                    "skips": [{ "skipped": true, "reason": "private browsing window" }]
                }),
            )
            .await
            .unwrap();
        store.flush().await.unwrap();
        store.close().await.unwrap();
    });
    drop(rt);
    wait_until_log_readable(&data.join("leveldb"));

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();

    app.press("Projects").unwrap();
    app.wait_for("Inferred projects").unwrap();
    app.wait_for("Editing the native timeline UI").unwrap();
    app.wait_for("Accepted · threshold 72%").unwrap();
    app.wait_for("Below threshold · 72%").unwrap();
    app.press("Tracking rules").unwrap();
    app.wait_for("Project tracking settings").unwrap();
    assert_no_raw_dumps(&app);

    app.press("Summaries").unwrap();
    app.wait_for("Summary events").unwrap();
    app.wait_for("Worked on the native timeline UI for an hour.")
        .unwrap();
    app.wait_for("Model gpt-4o-mini").unwrap();
    app.wait_for("321 tokens").unwrap();
    app.press("Summary schedule").unwrap();
    app.wait_for("Summary settings").unwrap();
    assert_no_raw_dumps(&app);

    app.press("Privacy / Data").unwrap();
    app.wait_for("Privacy settings").unwrap();
    app.press("Skip audit").unwrap();
    app.wait_for("Skip audit (recent events)").unwrap();
    app.wait_for("Skipped observations").unwrap();
    app.wait_for("private browsing window").unwrap();
    app.wait_for("password manager").unwrap();
    app.wait_for("Share").unwrap();
    assert_no_raw_dumps(&app);
    let blob = screen_blob(&app);
    assert!(
        blob.contains("private browsing window")
            && blob.contains("password manager")
            && blob.contains("67%")
            && blob.contains("33%"),
        "skip audit groups reasons with counts and share: {blob}"
    );
}

#[test]
fn number_inputs_keep_intermediate_text_while_editing() {
    let (mut app, _guard) = start("number-draft");
    app.wait_for("HyprRecal").unwrap();
    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    let field = "label:Capture interval (s)";
    app.wait_for(field).unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some("90"));

    // Clearing shows an empty controlled input instead of snapping back to
    // the draft's old value.
    app.clear(field).unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));

    // A lone minus sign is not a number yet, but must stay visible so a
    // multi-step negative value can be typed.
    app.type_text(field, "-").unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some("-"));
    app.type_text(field, "1").unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some("-1"));

    // Clear again and replace with a positive interval.
    app.clear(field).unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));
    app.type_text(field, "120").unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some("120"));
}

#[test]
fn provider_sections_hold_their_local_model_cards() {
    let (mut app, _guard) = start("provider-models");
    app.wait_for("HyprRecal").unwrap();
    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    app.press("Models & runtime").unwrap();
    app.wait_for("Local runtime").unwrap();
    app.wait_for("Local OCR model").unwrap();
    app.wait_for("Local embedding models").unwrap();
    app.wait_for("PP-OCR English (mobile)").unwrap();
    app.wait_for("BGE small English v1.5").unwrap();
    app.wait_for(r"text:/Local model 'bge-small-en-v1\.5' outputs 384-dimension vectors/")
        .unwrap();
    // The local model dropdown is the only model id entry.
    let blob = screen_blob(&app);
    assert!(!blob.contains("Local OCR model id"), "{blob}");
    assert!(!blob.contains("Local embedding model id"), "{blob}");
    app.press("label:Embedding model").unwrap();
    app.wait_for("role:option[BGE small English v1.5 (quantized)]")
        .unwrap();
    app.press("role:option[BGE small English v1.5 (quantized)]")
        .unwrap();
    app.wait_for(r"text:/Local model 'bge-small-en-v1\.5-q' outputs 384-dimension vectors/")
        .unwrap();
}

#[test]
fn provider_dropdowns_switch_builtin_and_custom_fields() {
    let (mut app, _guard) = start("provider-fields");
    app.wait_for("HyprRecal").unwrap();
    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    app.press("Models & runtime").unwrap();
    app.wait_for("label:OCR provider").unwrap();
    assert!(!screen_blob(&app).contains("OCR endpoint"));

    app.press("label:OCR provider").unwrap();
    app.wait_for("Custom URL").unwrap();
    app.press("Custom URL").unwrap();
    app.wait_for("OCR endpoint").unwrap();
    assert_eq!(
        app.screen()
            .input_text("label:OCR API key env var")
            .unwrap(),
        Some("HYPRRECAL_OCR_API_KEY")
    );

    app.press("label:Embedding provider").unwrap();
    app.type_text("label:Search Embedding provider", "OpenAI")
        .unwrap();
    app.wait_for("role:option[OpenAI]").unwrap();
    app.press("role:option[OpenAI]").unwrap();
    app.wait_for(r"text:/1536 dimensions/").unwrap();
    let blob = screen_blob(&app);
    assert!(!blob.contains("Embedding endpoint"), "{blob}");
    assert!(blob.contains("text-embedding-3-small"), "{blob}");
    assert!(blob.contains("1536 dimensions"), "{blob}");
    assert_eq!(
        app.screen()
            .input_text("label:Embedding API key env var")
            .unwrap(),
        Some("OPENAI_API_KEY")
    );

    // The LLM defaults to the custom URL provider, so its endpoint field is
    // visible; built-in LLM ids are offered in the same dropdown.
    app.wait_for("LLM endpoint").unwrap();
    app.press("label:LLM provider").unwrap();
    app.type_text("label:Search LLM provider", "OpenRouter")
        .unwrap();
    app.wait_for("role:option[OpenRouter]").unwrap();
    app.press("role:option[OpenRouter]").unwrap();
    app.wait_for(r"text:/openrouter/auto/").unwrap();
    let blob = screen_blob(&app);
    assert!(!blob.contains("LLM endpoint"), "{blob}");
    assert!(blob.contains("openrouter/auto"), "{blob}");
    assert_eq!(
        app.screen()
            .input_text("label:LLM API key env var")
            .unwrap(),
        Some("OPENROUTER_API_KEY")
    );
}

#[test]
fn local_model_sections_render_only_the_selected_card() {
    let (mut app, _guard) = start("model-picker");
    app.wait_for("HyprRecal").unwrap();
    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    app.press("Models & runtime").unwrap();
    app.wait_for("Local runtime").unwrap();
    app.wait_for("PP-OCR English (mobile)").unwrap();
    app.wait_for("BGE small English v1.5").unwrap();
    let blob = screen_blob(&app);
    assert!(
        !blob.contains("Refresh models"),
        "model sections use a picker instead of refresh buttons:\n{blob}"
    );
    assert!(
        !blob.contains("Paraphrase multilingual MiniLM"),
        "unselected embedding cards must not render:\n{blob}"
    );
    assert!(
        !blob.contains("BGE small English v1.5 (quantized)"),
        "unselected embedding cards must not render:\n{blob}"
    );
}

#[test]
fn llm_settings_live_under_models_and_runtime() {
    let (mut app, _guard) = start("llm-models-tab");
    app.wait_for("HyprRecal").unwrap();
    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    app.press("Models & runtime").unwrap();
    app.wait_for("LLM endpoint").unwrap();
    app.press("Integrations").unwrap();
    app.wait_for("Database").unwrap();
    assert!(!screen_blob(&app).contains("LLM endpoint"));
}

#[test]
fn saving_settings_reports_reload_failure_after_writing_config() {
    let (mut app, _guard) = start("save-reload");
    app.wait_for("HyprRecal").unwrap();
    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    app.wait_for("label:Capture interval (s)").unwrap();
    app.press("Save config").unwrap();
    app.wait_for(r"text:/Settings saved to config\.json, but daemon reload failed/")
        .unwrap();
    let path = hyprrecal_desktop_native::adapters::runtime::paths_from_env().config_path;
    assert!(
        path.exists(),
        "config.json is committed even when daemon reload fails"
    );
    let loaded = hyprrecal_desktop_native::adapters::config_store::load(
        &path,
        &hyprrecal_desktop_native::daemon::providers::EmbeddedCatalog,
    )
    .unwrap();
    assert_eq!(loaded.capture.interval_secs, 90);
}

#[test]
fn failed_chat_send_rolls_back_dangling_user_turn() {
    let (_guard, dir) = isolate("chat-failure");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut config = hyprrecal_desktop_native::daemon::config::Config::default();
    config.llm.endpoint = mock_failing_llm_server();
    config.llm.api_key_env = String::new();
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&config).unwrap(),
    )
    .unwrap();

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Copilot").unwrap();
    app.wait_for("Conversation").unwrap();
    app.type_text("text:Ask about your screen memory", "will this fail?")
        .unwrap();
    app.press("Send").unwrap();
    app.wait_for("text:/endpoint returned 500/").unwrap();
    // The failed turn is rolled back and the draft is restored for retry.
    app.wait_for("No messages yet").unwrap();
    app.wait_for("text:will this fail?").unwrap();
    assert!(
        app.screen().matches("text:You").map(|m| !m).unwrap_or(true),
        "user bubble must not remain in the conversation"
    );

    let history = data.join("chat_history.json");
    for _ in 0..100 {
        if let Ok(raw) = std::fs::read_to_string(&history) {
            let saved: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(saved, serde_json::json!([]), "no dangling user turn");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("chat history was not persisted after the failed send");
}

fn iso_ms(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap()
        .to_rfc3339()
}

/// Seed the daemon log with one capture in each lifecycle state across the
/// last 24 hours, then check the Timeline bar's legend, keyboard focus, and
/// structured hover tooltips.
#[test]
fn timeline_activity_bar_explains_rolling_status_blocks() {
    use std::time::{Duration, SystemTime};

    use nsh_core::platform::{Idiom, Os};
    use nsh_engine::{Clock, ColorScheme, Environment, Points, Size};

    let (_guard, dir) = isolate("activity");
    let data = dir.join("data");
    std::fs::create_dir_all(data.join("leveldb")).unwrap();

    let now = chrono::Utc::now().timestamp_millis();
    let min = 60_000_i64;
    let hour = 60 * min;
    let started = now - 4 * hour;
    let processed_at = now - 2 * hour;
    let skipped_at = now - hour;
    let pending_at = now - 2 * min;

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let store =
            hyprrecal_desktop_native::adapters::store::Store::open(&data.join("leveldb")).unwrap();
        store.init().await.unwrap();
        store
            .append("daemon_start", started, &serde_json::json!({"pid": 1}))
            .await
            .unwrap();
        store
            .append(
                "capture_run",
                processed_at,
                &serde_json::json!({
                    "run_id": "run-processed",
                    "status": "changed",
                    "started_at": iso_ms(processed_at),
                    "diff": { "changed_pixels": 12, "regions": 1 },
                }),
            )
            .await
            .unwrap();
        store
            .append(
                "capture_processed",
                processed_at + 5_000,
                &serde_json::json!({
                    "run_id": "run-processed",
                    "started_at": iso_ms(processed_at),
                    "outcome": "processed",
                    "reason": null,
                }),
            )
            .await
            .unwrap();
        store
            .append(
                "capture_run",
                skipped_at,
                &serde_json::json!({
                    // The daemon's capture_run shape uses `id`.
                    "id": "run-skipped",
                    "status": "skipped",
                    "started_at": iso_ms(skipped_at),
                }),
            )
            .await
            .unwrap();
        store
            .append(
                "capture_run",
                pending_at,
                &serde_json::json!({
                    "run_id": "run-pending",
                    "status": "changed",
                    "started_at": iso_ms(pending_at),
                    "diff": { "changed_pixels": 8, "regions": 1 },
                }),
            )
            .await
            .unwrap();
        store.flush().await.unwrap();
        store.close().await.unwrap();
    });
    drop(rt);
    wait_until_log_readable(&data.join("leveldb"));
    let crop_dir = data.join("crops").join("run-processed");
    std::fs::create_dir_all(&crop_dir).unwrap();
    // A valid 1×1 transparent PNG.
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x38,
        0xa1, 0x61, 0xf3, 0x1f, 0x00, 0x05, 0x14, 0x02, 0x2c, 0x1d, 0x50, 0x4f, 0x04, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    std::fs::write(crop_dir.join("0001.png"), PNG_1X1).unwrap();
    let frames_dir = data.join("frames");
    std::fs::create_dir_all(&frames_dir).unwrap();
    std::fs::write(frames_dir.join("run-processed.png"), PNG_1X1).unwrap();

    let mut config = EngineConfig::new(Root::of::<App>());
    config.viewport = Size::new(Points(1280.0), Points(900.0));
    config.environment = Environment {
        color_scheme: ColorScheme::Light,
        os: Os::Linux,
        idiom: Idiom::Desktop,
        ..Environment::default()
    };
    config.clock = Clock::manual(SystemTime::now());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Timeline").unwrap();
    app.wait_for("Last 24 hours").unwrap();
    app.wait_for("Screenshot stage").unwrap();
    // The latest run is selected automatically. It has no retained image.
    app.wait_for("run-pending").unwrap();
    app.wait_for("No retained image").unwrap();
    for status in ["Inactive", "Skipped", "Pending", "Processed"] {
        app.wait_for(status).unwrap();
    }
    assert!(
        !app.shows("Daemon inactive — no data available"),
        "tooltips stay hidden until hovered or focused"
    );

    // Keyboard focus reaches each block and shows its explanation at once.
    // The selected block summary repeats some primary phrases, so focus is
    // detected by explanations that only the block tooltips show while the
    // selected pending block is on screen.
    let explanations = [
        "Daemon inactive — no data available",
        "Daemon active — no data available",
        "Captured and waiting for processing",
        "Captured and fully processed",
        "1 item skipped",
    ];
    let shown = |app: &Headless| explanations.iter().any(|text| app.shows(text));
    let mut focused = false;
    for _ in 0..96 {
        app.press_key("tab").unwrap();
        if shown(&app) {
            focused = true;
            break;
        }
    }
    assert!(
        focused,
        "Tab must reach the focusable activity blocks and open their tooltips"
    );
    assert!(app.shows("Daemon inactive — no data available"));
    // Moving focus to the next block replaces the previous explanation.
    app.press_key("tab").unwrap();
    assert!(!app.shows("Daemon inactive — no data available"));
    assert!(app.shows("Daemon active — no data available"));

    // Leaving the bar dismisses the focus tooltip.
    let mut left = false;
    for _ in 0..64 {
        app.press_key("tab").unwrap();
        if !shown(&app) {
            left = true;
            break;
        }
    }
    assert!(
        left,
        "moving focus off the bar closes the focused block's tooltip"
    );

    // Hover each status: structured tooltip counts and an update between
    // blocks (no stale tooltip content).
    app.hover("label:/^Pending:/").unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    app.wait_for("Captures").unwrap();
    app.wait_for("Captured and waiting for processing").unwrap();

    app.hover("label:/^Skipped:/").unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    app.wait_for("1 item skipped").unwrap();
    assert!(
        !app.shows("Captured and waiting for processing"),
        "the previous block's tooltip closes when the pointer moves"
    );

    app.hover("label:/^Processed:/").unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    assert!(
        !app.shows("Captures") && !app.shows("1 item skipped"),
        "the pending and skipped tooltips close when the processed block opens"
    );
    app.wait_for("Captured and fully processed").unwrap();

    // Grey blocks distinguish a stopped daemon from an active daemon that
    // recorded no captures.
    app.hover("label:/^Inactive: Daemon inactive/ >> nth=0")
        .unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    app.wait_for("Daemon inactive — no data available").unwrap();
    assert!(!app.shows("Captured and fully processed"));

    app.hover("label:/^Inactive: Daemon active/ >> nth=0")
        .unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    app.wait_for("Daemon active — no data available").unwrap();

    // Pressing a block moves the stage and activity section to that block's
    // runs. The processed block shows its retained full frame; the skipped
    // block accepts the daemon's `id` field and has no retained image.
    app.press("label:/^Processed:/").unwrap();
    app.wait_for("run-processed").unwrap();
    app.wait_for("Full frame for capture run run-processed")
        .unwrap();
    assert!(
        app.screen().selected("label:/^Processed:/").unwrap(),
        "the pressed block shows its selected state"
    );
    app.press("label:/^Skipped:/").unwrap();
    app.wait_for("run-skipped").unwrap();
    app.wait_for("No retained image").unwrap();
    assert!(app.screen().selected("label:/^Skipped:/").unwrap());
    assert!(!app.screen().selected("label:/^Processed:/").unwrap());

    assert_no_raw_dumps(&app);
}

#[test]
fn activity_theme_tokens_parse_in_light_and_dark() {
    let (theme, ignored) =
        nsh_base::Theme::from_json_lenient(include_str!("../theme.json")).unwrap();
    assert!(ignored.is_empty(), "theme.json ignored tokens: {ignored:?}");
    for name in [
        "activity-inactive",
        "activity-skipped",
        "activity-pending",
        "activity-processed",
        "scrim",
    ] {
        let color = theme
            .color(name)
            .unwrap_or_else(|| panic!("theme token {name} must resolve"));
        assert!(color.light.a > 0.0, "{name} light color must be visible");
        assert!(color.dark.a > 0.0, "{name} dark color must be visible");
        assert_ne!(
            color.light, color.dark,
            "{name} must adapt between light and dark"
        );
    }
}

/// Two capture runs in one activity block: the stage header's previous and
/// next controls move the selection between them.
#[test]
fn timeline_previous_and_next_move_between_runs_in_a_block() {
    use nsh_core::platform::{Idiom, Os};
    use nsh_engine::{Clock, ColorScheme, Environment, Points, Size};
    use std::time::SystemTime;

    let (_guard, dir) = isolate("run-nav");
    let data = dir.join("data");
    std::fs::create_dir_all(data.join("leveldb")).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let old = now - 60_000;
    let new = now - 30_000;
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let store =
            hyprrecal_desktop_native::adapters::store::Store::open(&data.join("leveldb")).unwrap();
        store.init().await.unwrap();
        store
            .append(
                "daemon_start",
                now - 120_000,
                &serde_json::json!({ "pid": 1 }),
            )
            .await
            .unwrap();
        for (at, id) in [(old, "run-old"), (new, "run-new")] {
            store
                .append(
                    "capture_run",
                    at,
                    &serde_json::json!({
                        "run_id": id,
                        "status": "changed",
                        "started_at": iso_ms(at),
                    }),
                )
                .await
                .unwrap();
        }
        store.flush().await.unwrap();
        store.close().await.unwrap();
    });
    drop(rt);
    wait_until_log_readable(&data.join("leveldb"));

    let mut config = EngineConfig::new(Root::of::<App>());
    config.clock = Clock::manual(SystemTime::now());
    config.viewport = Size::new(Points(1280.0), Points(900.0));
    config.environment = Environment {
        os: Os::Linux,
        idiom: Idiom::Desktop,
        color_scheme: ColorScheme::Light,
        ..Environment::default()
    };
    let mut app = Headless::start(config).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Timeline").unwrap();
    app.wait_for("Screenshot stage").unwrap();
    // The newest run is selected automatically.
    app.wait_for("run-new").unwrap();
    app.wait_for("Run 2 of 2 in block").unwrap();
    app.press("Previous capture in block").unwrap();
    app.wait_for("run-old").unwrap();
    app.wait_for("Run 1 of 2 in block").unwrap();
    app.press("Next capture in block").unwrap();
    app.wait_for("run-new").unwrap();
    assert_no_raw_dumps(&app);
}

/// Activity bar segments are buttons: Enter and Space select the block that
/// has keyboard focus.
#[test]
fn timeline_bar_blocks_activate_from_the_keyboard() {
    use nsh_core::platform::{Idiom, Os};
    use nsh_engine::{Clock, ColorScheme, Environment, Points, Size};
    use std::time::SystemTime;

    let (_guard, dir) = isolate("bar-keyboard");
    let data = dir.join("data");
    std::fs::create_dir_all(data.join("leveldb")).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let store =
            hyprrecal_desktop_native::adapters::store::Store::open(&data.join("leveldb")).unwrap();
        store.init().await.unwrap();
        store
            .append(
                "daemon_start",
                now - 2 * 3_600_000,
                &serde_json::json!({ "pid": 1 }),
            )
            .await
            .unwrap();
        store
            .append(
                "capture_run",
                now - 60_000,
                &serde_json::json!({
                    "run_id": "run-pending",
                    "status": "changed",
                    "started_at": iso_ms(now - 60_000),
                }),
            )
            .await
            .unwrap();
        store.flush().await.unwrap();
        store.close().await.unwrap();
    });
    drop(rt);
    wait_until_log_readable(&data.join("leveldb"));

    let mut config = EngineConfig::new(Root::of::<App>());
    config.clock = Clock::manual(SystemTime::now());
    config.viewport = Size::new(Points(1280.0), Points(900.0));
    config.environment = Environment {
        os: Os::Linux,
        idiom: Idiom::Desktop,
        color_scheme: ColorScheme::Light,
        ..Environment::default()
    };
    let mut app = Headless::start(config).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Timeline").unwrap();
    app.wait_for("Last 24 hours").unwrap();
    app.wait_for("run-pending").unwrap();

    // Enter on an inactive block moves the stage to it.
    let mut reached = false;
    for _ in 0..96 {
        app.press_key("tab").unwrap();
        if app.shows("Daemon inactive — no data available") {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab must reach an inactive activity block");
    app.press_key("enter").unwrap();
    app.wait_for("No capture run in this block").unwrap();

    // Space on the pending block selects its run again.
    let mut reached = false;
    for _ in 0..96 {
        app.press_key("tab").unwrap();
        if app.shows("Captured and waiting for processing") {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab must reach the pending activity block");
    app.press_key("space").unwrap();
    app.wait_for("run-pending").unwrap();
    assert!(
        app.screen().selected("label:/^Pending:/").unwrap(),
        "Space selects the focused block"
    );
    assert_no_raw_dumps(&app);
}

/// A curated original that is gone and a full_frame run whose file is
/// missing each explain the retention state, and out-of-bounds or zero-size
/// regions are dropped instead of drawn.
#[test]
fn timeline_explains_missing_originals_and_clamps_regions() {
    use hyprrecal_desktop_native::daemon::{
        diff::{DiffAlgorithm, DiffStats, Rect},
        focus::FocusInfo,
        records::{CaptureManifest, MANIFEST_EVENT, MANIFEST_SCHEMA_VERSION, OriginalImage},
    };
    use nsh_core::platform::{Idiom, Os};
    use nsh_engine::{Clock, ColorScheme, Environment, Points, Size};
    use std::time::SystemTime;

    let (_guard, dir) = isolate("retention");
    let data = dir.join("data");
    std::fs::create_dir_all(data.join("leveldb")).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let manifest = |run_id: &str, mode: &str, captured: String| {
        let valid = Rect {
            x: 100,
            y: 100,
            width: 200,
            height: 100,
        };
        let outside = Rect {
            x: 5000,
            y: 100,
            width: 10,
            height: 10,
        };
        let empty = Rect {
            x: 10,
            y: 10,
            width: 0,
            height: 10,
        };
        CaptureManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            run_id: run_id.into(),
            captured_at: captured.clone(),
            trigger: "interval".into(),
            focus: FocusInfo {
                class: "dev.hyprrecal".into(),
                title: "HyprRecal".into(),
                workspace_id: 1,
                workspace_name: "1".into(),
                ..Default::default()
            },
            window: Default::default(),
            original: OriginalImage {
                width: 1920,
                height: 1080,
                sha256: "frame-sha".into(),
                bytes: 2048,
                stored: false,
                path: None,
                retention_mode: mode.into(),
            },
            crops: vec![],
            diff: DiffStats {
                algorithm: DiffAlgorithm::AbsDiff,
                width: 1920,
                height: 1080,
                threshold: 20,
                changed_pixels: 128,
                changed_ratio: 0.01,
                components: 3,
                is_idle: false,
                regions: vec![valid, outside, empty],
                computed_at: captured,
            },
        }
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let store =
            hyprrecal_desktop_native::adapters::store::Store::open(&data.join("leveldb")).unwrap();
        store.init().await.unwrap();
        store
            .append(
                "daemon_start",
                now - 120_000,
                &serde_json::json!({ "pid": 1 }),
            )
            .await
            .unwrap();
        for (offset, run_id, mode) in [
            (60_000, "run-curated", "curated"),
            (30_000, "run-full-missing", "full_frame"),
        ] {
            let at = now - offset;
            store
                .append(
                    MANIFEST_EVENT,
                    at,
                    &serde_json::to_value(manifest(run_id, mode, iso_ms(at))).unwrap(),
                )
                .await
                .unwrap();
            store
                .append(
                    "capture_run",
                    at + 100,
                    &serde_json::json!({
                        "run_id": run_id,
                        "status": "changed",
                        "started_at": iso_ms(at),
                    }),
                )
                .await
                .unwrap();
        }
        store.flush().await.unwrap();
        store.close().await.unwrap();
    });
    drop(rt);
    wait_until_log_readable(&data.join("leveldb"));

    let mut config = EngineConfig::new(Root::of::<App>());
    config.clock = Clock::manual(SystemTime::now());
    config.viewport = Size::new(Points(1280.0), Points(900.0));
    config.environment = Environment {
        os: Os::Linux,
        idiom: Idiom::Desktop,
        color_scheme: ColorScheme::Light,
        ..Environment::default()
    };
    let mut app = Headless::start(config).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Timeline").unwrap();
    app.wait_for("Screenshot stage").unwrap();
    // The newest run is selected: its full_frame original is missing.
    app.wait_for("run-full-missing").unwrap();
    app.wait_for(
        "Full screenshot file is missing for this run. Hover or focus a retained region for extracted text.",
    )
    .unwrap();
    // Three manifest regions clamp to the one that fits the frame.
    app.wait_for("1 changed region").unwrap();
    assert!(
        app.screen().layout("id:stage-region-0").unwrap().is_some(),
        "the in-bounds region is drawn"
    );
    assert!(
        app.screen().layout("id:stage-region-1").unwrap().is_none(),
        "out-of-bounds and zero-size regions are dropped"
    );
    app.press("Previous capture in block").unwrap();
    app.wait_for("run-curated").unwrap();
    app.wait_for(
        "Full screenshot was not retained: the curated original was removed or expired. Hover or focus a retained region for extracted text.",
    )
    .unwrap();
    assert_no_raw_dumps(&app);
}

#[test]
fn shared_tabs_open_on_first_tab_and_move_with_arrow_keys() {
    use nsh_core::platform::{Idiom, Os};
    use nsh_engine::{Clock, ColorScheme, Environment, Points, Size};
    let (_guard, _dir) = isolate("tabs");
    let mut config = EngineConfig::new(Root::of::<App>());
    config.clock = Clock::manual(std::time::SystemTime::now());
    config.viewport = Size::new(Points(1200.0), Points(800.0));
    config.environment = Environment {
        os: Os::Linux,
        idiom: Idiom::Desktop,
        color_scheme: ColorScheme::Light,
        ..Environment::default()
    };
    let mut app = Headless::start(config).unwrap();
    app.wait_for("HyprRecal").unwrap();

    app.press("Projects").unwrap();
    app.wait_for("Search inferred projects").unwrap();
    // Tab focus enters the shared tab list at the selected tab; arrow keys
    // move selection and activate the focused tab.
    let mut moved = false;
    for _ in 0..48 {
        app.press_key("tab").unwrap();
        app.press_key("right").unwrap();
        if app.shows("Project tracking settings") {
            moved = true;
            break;
        }
    }
    assert!(moved, "Right arrow on the tab list selects the next tab");
    app.press_key("left").unwrap();
    app.wait_for("Search inferred projects").unwrap();

    app.press("Summaries").unwrap();
    app.wait_for("Summary events").unwrap();
    app.wait_for("label:Search summary events").unwrap();

    app.press("Copilot").unwrap();
    app.wait_for("Conversation").unwrap();
    app.wait_for("Conversations").unwrap();

    app.press("Privacy / Data").unwrap();
    app.wait_for("Privacy settings").unwrap();
    app.wait_for("Retention mode").unwrap();

    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    app.wait_for("Change detection").unwrap();
}

#[test]
fn settings_no_longer_duplicate_owned_sections() {
    let (mut app, _guard) = start("dedupe");
    app.wait_for("HyprRecal").unwrap();
    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    for (tab, expected) in [
        ("Capture & diff", "Capture settings"),
        ("Models & runtime", "Local runtime"),
        ("Automations", "Automation owners"),
        ("Integrations", "Database"),
        ("Desktop & daemon", "Desktop settings"),
    ] {
        app.press(tab).unwrap();
        app.wait_for(expected).unwrap();
        let blob = screen_blob(&app);
        for forbidden in [
            "Retention mode",
            "Project tracking enabled",
            "Hourly summaries",
            "Skip audit (recent events)",
        ] {
            assert!(
                !blob.contains(forbidden),
                "Settings → {tab} must not duplicate {forbidden:?}:\n{blob}"
            );
        }
    }
    assert_no_raw_dumps(&app);

    app.press("Projects").unwrap();
    app.press("Tracking rules").unwrap();
    app.wait_for("Project tracking enabled").unwrap();
    assert!(!screen_blob(&app).contains("Hourly summaries"));

    app.press("Summaries").unwrap();
    app.press("Summary schedule").unwrap();
    app.wait_for("Hourly summaries").unwrap();
    assert!(!screen_blob(&app).contains("Project tracking enabled"));

    app.press("Privacy / Data").unwrap();
    app.wait_for("Retention mode").unwrap();
    let blob = screen_blob(&app);
    assert!(!blob.contains("Hourly summaries"));
    assert!(!blob.contains("Project tracking enabled"));
}

#[test]
fn notes_archive_and_delete_require_confirmation() {
    let (_guard, dir) = isolate("notes-archive");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("notes.json"),
        serde_json::json!([
            {
                "id": "note_archived",
                "title": "Archived note",
                "content": "Old context",
                "projectId": null,
                "createdAt": "2026-01-01T00:00:00Z",
                "updatedAt": "2026-01-01T00:00:00Z",
                "version": 1,
                "source": "test",
                "archived": true
            },
            {
                "id": "note_active",
                "title": "Active note",
                "content": "Current context",
                "projectId": null,
                "createdAt": "2026-01-02T00:00:00Z",
                "updatedAt": "2026-01-02T00:00:00Z",
                "version": 1,
                "source": "test",
                "archived": false
            }
        ])
        .to_string(),
    )
    .unwrap();

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Copilot").unwrap();
    app.wait_for("Conversation").unwrap();
    app.press("Notes").unwrap();
    app.wait_for("Active note").unwrap();
    assert!(
        !screen_blob(&app).contains("Archived note"),
        "archived notes stay hidden until requested"
    );

    // Search filters notes by title or content.
    app.type_text("label:Search notes", "Current").unwrap();
    app.wait_for("Showing 1 of 1 note").unwrap();
    app.clear("label:Search notes").unwrap();

    app.press("Show archived notes").unwrap();
    app.wait_for("Archived note").unwrap();
    app.press("Archived note").unwrap();
    app.wait_for("Editor").unwrap();
    app.press("Delete note").unwrap();
    app.wait_for("Confirm delete note").unwrap();
    app.press("Confirm delete note").unwrap();
    app.wait_for("Note deleted.").unwrap();

    for _ in 0..100 {
        let raw = std::fs::read_to_string(data.join("notes.json")).unwrap();
        let notes: serde_json::Value = serde_json::from_str(&raw).unwrap();
        if !raw.contains("note_archived") {
            assert_eq!(notes.as_array().unwrap().len(), 1);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("deleted note still present in notes.json");
}

#[test]
fn archiving_the_active_chat_session_selects_another_one() {
    let (_guard, dir) = isolate("chat-archive-active");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("chat_sessions.json"),
        serde_json::json!([
            {
                "id": "s1",
                "title": "First chat",
                "updatedAt": "2026-01-02T00:00:00Z",
                "archived": false,
                "messages": [{ "role": "assistant", "content": "alpha answer" }]
            },
            {
                "id": "s2",
                "title": "Second chat",
                "updatedAt": "2026-01-03T00:00:00Z",
                "archived": false,
                "messages": [{ "role": "assistant", "content": "beta answer" }]
            }
        ])
        .to_string(),
    )
    .unwrap();

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Copilot").unwrap();
    // The newest session is active.
    app.wait_for("beta answer").unwrap();

    // Archiving the active session must move the active transcript.
    app.press("Archive >> nth=0").unwrap();
    app.wait_for("Conversation archived.").unwrap();
    app.wait_for("alpha answer").unwrap();

    for _ in 0..100 {
        if let Ok(raw) = std::fs::read_to_string(data.join("chat_sessions.json"))
            && let Ok(sessions) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            let sessions = sessions.as_array().unwrap();
            let s2 = sessions.iter().find(|s| s["id"] == "s2").unwrap();
            if s2["archived"] == true {
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("archiving the active session was not persisted");
}

#[test]
fn chat_sessions_are_listed_searched_and_cleared_individually() {
    let (_guard, dir) = isolate("chat-sessions");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("chat_sessions.json"),
        serde_json::json!([
            {
                "id": "s1",
                "title": "First chat",
                "updatedAt": "2026-01-02T00:00:00Z",
                "archived": false,
                "messages": [
                    { "role": "user", "content": "alpha question" },
                    { "role": "assistant", "content": "alpha answer" }
                ]
            },
            {
                "id": "s2",
                "title": "Second chat",
                "updatedAt": "2026-01-03T00:00:00Z",
                "archived": false,
                "messages": [
                    { "role": "user", "content": "beta question" },
                    { "role": "assistant", "content": "beta answer" }
                ]
            }
        ])
        .to_string(),
    )
    .unwrap();

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Copilot").unwrap();
    app.wait_for("Conversation").unwrap();
    app.wait_for("First chat").unwrap();
    app.wait_for("Second chat").unwrap();
    app.wait_for("2 conversations").unwrap();
    app.wait_for("beta answer").unwrap();

    // Search saved conversations by message text.
    app.type_text("label:Search conversations", "alpha")
        .unwrap();
    app.wait_for("1 conversation").unwrap();
    app.clear("label:Search conversations").unwrap();
    app.wait_for("2 conversations").unwrap();

    // Select the first session and delete it with confirmation.
    app.press("First chat").unwrap();
    app.wait_for("alpha answer").unwrap();
    // Rows sort by updated time: Second chat is first, First chat second.
    app.press("Delete >> nth=1").unwrap();
    app.wait_for("Confirm delete").unwrap();
    app.press("Confirm delete").unwrap();
    app.wait_for("Conversation deleted.").unwrap();
    app.wait_for("1 conversation").unwrap();

    // Clear applies to the active session only.
    app.press("Clear").unwrap();
    app.wait_for("No messages yet").unwrap();
    for _ in 0..100 {
        if let Ok(raw) = std::fs::read_to_string(data.join("chat_sessions.json"))
            && let Ok(sessions) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            let sessions = sessions.as_array().unwrap();
            if sessions.len() == 1 {
                assert_eq!(sessions[0]["id"], "s2");
                assert!(
                    sessions[0]["messages"].as_array().unwrap().is_empty(),
                    "Clear removes only the active session transcript"
                );
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("chat session changes were not persisted");
}

#[test]
fn timeline_history_controls_change_day_and_validate_jump_date() {
    use nsh_core::platform::{Idiom, Os};
    use nsh_engine::{Clock, ColorScheme, Environment, Points, Size};
    let (_guard, _dir) = isolate("timeline-history");
    let mut config = EngineConfig::new(Root::of::<App>());
    config.clock = Clock::manual(std::time::SystemTime::now());
    config.viewport = Size::new(Points(1200.0), Points(800.0));
    config.environment = Environment {
        os: Os::Linux,
        idiom: Idiom::Desktop,
        color_scheme: ColorScheme::Light,
        ..Environment::default()
    };
    let mut app = Headless::start(config).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.wait_for(r"text:/^Last snapshot:/").unwrap();
    let today = chrono::Local::now().date_naive();
    let yesterday = today.checked_sub_days(chrono::Days::new(1)).unwrap();
    app.wait_for(&format!("text:History day: {}", today.format("%Y-%m-%d")))
        .unwrap();

    app.press("Previous day").unwrap();
    app.wait_for(&format!(
        "text:History day: {}",
        yesterday.format("%Y-%m-%d")
    ))
    .unwrap();
    app.settle();
    app.press("Next day").unwrap();
    app.wait_for(&format!("text:History day: {}", today.format("%Y-%m-%d")))
        .unwrap();
    app.settle();

    app.type_text("label:Jump to date", "2026-13-99").unwrap();
    app.press("Go to date").unwrap();
    app.wait_for("Enter a date as YYYY-MM-DD.").unwrap();
    app.settle();
    app.clear("label:Jump to date").unwrap();
    app.type_text("label:Jump to date", "2026-01-15").unwrap();
    app.press("Go to date").unwrap();
    app.wait_for("text:History day: 2026-01-15").unwrap();
    app.settle();

    // Next day advances from a future jumped-to date instead of clamping back.
    app.clear("label:Jump to date").unwrap();
    app.type_text("label:Jump to date", "2099-01-01").unwrap();
    app.press("Go to date").unwrap();
    app.wait_for("text:History day: 2099-01-01").unwrap();
    app.settle();
    app.press("Next day").unwrap();
    app.wait_for("text:History day: 2099-01-02").unwrap();
}

#[test]
fn corrupt_chat_sessions_report_an_error_and_are_not_overwritten() {
    let (_guard, dir) = isolate("chat-sessions-corrupt");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("chat_history.json"),
        serde_json::json!([{ "role": "user", "content": "legacy question" }]).to_string(),
    )
    .unwrap();
    std::fs::write(data.join("chat_sessions.json"), "{not valid json").unwrap();

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Copilot").unwrap();
    app.wait_for("Conversation").unwrap();
    app.wait_for("text:/Saved conversations could not be loaded/")
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(data.join("chat_sessions.json")).unwrap(),
        "{not valid json"
    );

    app.press("New chat").unwrap();
    app.wait_for("text:/Conversation save failed/").unwrap();
    assert_eq!(
        std::fs::read_to_string(data.join("chat_sessions.json")).unwrap(),
        "{not valid json",
        "a corrupt session store is left untouched for recovery"
    );
}

#[test]
fn in_flight_chat_turn_commits_to_its_originating_session() {
    let (_guard, dir) = isolate("chat-in-flight");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let sessions = serde_json::json!([
        {
            "id": "s1",
            "title": "First chat",
            "updatedAt": "2026-01-03T00:00:00Z",
            "archived": false,
            "messages": [
                { "role": "user", "content": "first question" },
                { "role": "assistant", "content": "first answer" }
            ]
        },
        {
            "id": "s2",
            "title": "Second chat",
            "updatedAt": "2026-01-02T00:00:00Z",
            "archived": false,
            "messages": [
                { "role": "user", "content": "second question" },
                { "role": "assistant", "content": "second answer" }
            ]
        }
    ]);
    std::fs::write(data.join("chat_sessions.json"), sessions.to_string()).unwrap();
    let (endpoint, seen, release) = mock_blocking_llm_server();
    let mut config = hyprrecal_desktop_native::daemon::config::Config::default();
    config.llm.endpoint = endpoint;
    config.llm.api_key_env = String::new();
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&config).unwrap(),
    )
    .unwrap();

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Copilot").unwrap();
    app.wait_for("Conversation").unwrap();
    app.wait_for("first answer").unwrap();
    app.type_text("text:Ask about your screen memory", "pending question")
        .unwrap();
    app.press("Send").unwrap();
    seen.recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();

    // Session actions are disabled while the turn is in flight.
    let _ = app.press("New chat");
    let _ = app.press("Second chat");
    let _ = app.press("Clear");
    release.send(()).unwrap();
    app.wait_for("Delayed answer.").unwrap();

    for _ in 0..100 {
        if let Ok(raw) = std::fs::read_to_string(data.join("chat_sessions.json"))
            && let Ok(sessions) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            let list = sessions.as_array().unwrap();
            if list.len() == 2 {
                let first = list.iter().find(|s| s["id"] == "s1").unwrap();
                let second = list.iter().find(|s| s["id"] == "s2").unwrap();
                let first_text = first["messages"].to_string();
                if first_text.contains("Delayed answer.") {
                    assert!(first_text.contains("pending question"));
                    assert!(second["messages"].to_string().contains("second answer"));
                    assert!(!second["messages"].to_string().contains("Delayed answer."));
                    return;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("delayed chat answer did not persist in its originating session");
}
