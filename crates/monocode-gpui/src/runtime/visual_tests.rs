use super::*;
use std::{os::unix::fs::PermissionsExt, path::PathBuf};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn silent_provider_visual_is_saved_and_acknowledged_before_streaming_resumes() {
    visual_turn(None);
}

#[test]
fn visualize_command_sends_required_workflow_and_keeps_the_visible_request() {
    visual_turn(Some(""));
    visual_turn(Some("Compare the two approaches"));
}

fn visual_turn(request: Option<&str>) {
    let fixture = Fixture(std::env::temp_dir().join(format!(
        "monocode-runtime-visual-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    )));
    std::fs::create_dir_all(&fixture.0).unwrap();
    let prompt = match request {
        Some("") => "/visualize".to_owned(),
        Some(request) => format!("/visualize {request}"),
        None => "Show a native visual".to_owned(),
    };
    let prepared_prompt = request.map(monocode_core::visual_bridge::requested_prompt);
    std::fs::write(
        fixture.0.join("expected-prompt.txt"),
        prepared_prompt.as_ref().unwrap_or(&prompt),
    )
    .unwrap();
    image::RgbaImage::from_pixel(3, 2, image::Rgba([32, 64, 192, 255]))
        .save(fixture.0.join("result.png"))
        .unwrap();
    let binary = fixture.0.join("mock-provider");
    std::fs::write(&binary, r#"#!/usr/bin/env python3
import json, os, socket, sys, time
def send(value):
    print(json.dumps(value), flush=True)
for line in sys.stdin:
    value = json.loads(line)
    if value.get('id') == 1:
        send({'id': 1, 'result': {}})
    elif value.get('id') == 2:
        assert value['method'] == 'thread/start'
        send({'id': 2, 'result': {'thread': {'id': 'native-visual-test'}}})
    elif value.get('id') == 3:
        assert value['method'] == 'turn/start'
        with open('expected-prompt.txt') as expected:
            assert value['params']['input'] == [{'type': 'text', 'text': expected.read()}], 'The provider must receive the prepared prompt'
        send({'method': 'item/agentMessage/delta', 'params': {'itemId': 'before', 'delta': 'Before the visual.'}})
        time.sleep(0.05)
        address, port = os.environ['MONOCODE_VISUAL_ENDPOINT'].rsplit(':', 1)
        with socket.create_connection((address, int(port)), timeout=4) as connection:
            connection.settimeout(4)
            request = {
                'session': int(os.environ['MONOCODE_VISUAL_SESSION']),
                'token': os.environ['MONOCODE_VISUAL_TOKEN'],
                    'request_id': 'runtime-integration-request-' + str(os.getpid()),
                'document': {
                    'id': 'runtime-native', 'title': 'Native result',
                    'source': 'return () => visual.column([visual.text(' + json.dumps('a' * 3000) + '),visual.file("result.png")]);'
                }
            }
            connection.sendall((json.dumps(request) + '\n').encode())
            # No stdout events are emitted while awaiting publication. Without
            # the provider heartbeat, neither the save nor this reply can occur.
            response = json.loads(connection.makefile('rb').readline())
            assert response['ok'] is True, response
            assert response['result']['saved'] is True, response
            assert response['result']['previews']['saved'] == 1, response
            assert response['result']['display'] == 'pending_visible_paint', response
            os.remove("result.png")
            with open('acknowledged.json', 'w') as output:
                json.dump(response, output)
        deadline = time.monotonic() + 4
        while not os.path.exists('saved-observed'):
            assert time.monotonic() < deadline, 'Live visual update never arrived'
            time.sleep(0.01)
        send({'method': 'item/agentMessage/delta', 'params': {'itemId': 'after', 'delta': 'After the visual.'}})
        send({'method': 'turn/completed', 'params': {'turn': {'status': 'completed'}}})
        break
"#).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let store = Store::open_monocode(&fixture.0.join("sessions.db")).unwrap();
    let summary = store.create("codex", fixture.0.to_str().unwrap()).unwrap();
    let session = summary.id;
    let store = Arc::new(Mutex::new(store));
    let worker_store = store.clone();
    let (updates, receive) = async_channel::bounded(64);
    let (_controls, control_rx) = std::sync::mpsc::channel();
    let visible_prompt = prompt.clone();
    let worker = std::thread::spawn(move || {
        run_turn_using(
            TurnInput {
                summary,
                prompt,
                settings: Settings {
                    prepared_prompt,
                    ..Default::default()
                },
            },
            control_rx,
            worker_store,
            Arc::new(AtomicBool::new(false)),
            updates,
            |_| Some(binary),
        );
    });
    let mut live_visual = false;
    let final_status = loop {
        let update = receive
            .recv_blocking()
            .expect("Runtime closed before its final update");
        if !update.finished && update.rows.iter().any(|row| row.role == "visual") {
            let saved = locked(&store).unwrap().load(session).unwrap();
            let visual_rows = saved
                .rows
                .iter()
                .filter(|row| row.role == "visual")
                .collect::<Vec<_>>();
            assert!(
                visual_rows.len() >= 2,
                "The large visual must use bounded transcript chunks"
            );
            assert!(
                visual_rows
                    .iter()
                    .all(|row| row.text.len() <= monocode_core::transcript::ROW_BYTES)
            );
            let text = visual_rows
                .iter()
                .map(|row| row.text.as_str())
                .collect::<String>();
            let document: monocode_core::visual::VisualDocument =
                serde_json::from_str(&text).unwrap();
            assert_eq!(document.id, "runtime-native");
            live_visual = true;
            std::fs::write(fixture.0.join("saved-observed"), "saved").unwrap();
        }
        if update.finished {
            break update.status;
        }
    };
    worker.join().unwrap();
    assert_eq!(final_status, "Ready");
    assert!(live_visual, "The visual must arrive before the turn ends");
    let acknowledgment: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture.0.join("acknowledged.json")).unwrap())
            .unwrap();
    assert_eq!(acknowledgment["result"]["saved"], true);
    let saved = locked(&store).unwrap().load(session).unwrap();
    assert_eq!(
        saved
            .rows
            .iter()
            .filter(|row| row.is_prompt())
            .map(|row| row.text.as_str())
            .collect::<String>(),
        visible_prompt
    );
    let before = saved
        .rows
        .iter()
        .position(|row| row.text.contains("Before the visual."))
        .unwrap();
    let visual = saved
        .rows
        .iter()
        .position(|row| row.role == "visual")
        .unwrap();
    let after = saved
        .rows
        .iter()
        .position(|row| row.text.contains("After the visual."))
        .unwrap();
    assert!(before < visual && visual < after);
    let archive = monocode_core::visual::preview::Archive::new(
        locked(&store)
            .unwrap()
            .thread_dir(session)
            .unwrap()
            .unwrap(),
    )
    .visual("runtime-native", saved.rows[visual].sent_at);
    assert!(!fixture.0.join("result.png").exists());
    assert!(
        archive
            .read(&["result.png", "", "1", "0", ""])
            .unwrap()
            .is_some(),
        "published preview was lost after deleting its source"
    );
    let settings = locked(&store)
        .unwrap()
        .agent_settings(session)
        .unwrap()
        .unwrap();
    assert!(
        settings.environment.is_empty(),
        "Transport capabilities must not be persisted"
    );
}

// These checks need neither a provider nor a visible transcript.
mod capture {
    use super::*;
    use monocode_core::visual::preview::Archive;
    use visual_capture::Capture;

    fn setup() -> (Fixture, Database, i64, Request, Archive) {
        let fixture = Fixture(std::env::temp_dir().join(format!(
            "monocode-capture-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        )));
        let cwd = fixture.0.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let db = Store::open_monocode(&fixture.0.join("sessions.db")).unwrap();
        let session = db.create("codex", cwd.to_str().unwrap()).unwrap().id;
        let archive = Archive::new(db.thread_dir(session).unwrap().unwrap());
        let request = Request {
            kind: Kind::Codex,
            binary: PathBuf::new(),
            cwd,
            prompt: String::new(),
            provider_id: None,
            model: None,
            settings: Settings::default(),
        };
        (fixture, Arc::new(Mutex::new(db)), session, request, archive)
    }

    fn image_at(path: &std::path::Path, red: u8) {
        image::RgbaImage::from_pixel(2, 1, image::Rgba([red, 64, 192, 255]))
            .save(path)
            .unwrap();
    }

    fn stored(archive: &Archive, path: &str) -> Option<Vec<u8>> {
        archive.read(&[path, "", "1", "0", ""]).unwrap()
    }

    fn wait_for(archive: &Archive, path: &str) -> Vec<u8> {
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        loop {
            if let Some(data) = stored(archive, path) {
                return data;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing background capture {path}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn closed_markdown_is_saved_before_settle_and_new_rows_keep_their_own_version() {
        let (_fixture, store, id, request, archive) = setup();
        let path = request.cwd.join("result.png");
        image_at(&path, 11);
        let mut capture = Capture::new(&store, id, &request).unwrap();
        let mut t = Transcript::default();
        t.begin("user");
        t.append("Bir örnek ver");
        let first = t.begin("assistant");
        t.rows[first].sent_at = Some(101);
        t.append(&"a".repeat(monocode_core::transcript::ROW_BYTES - 6));
        t.append("\n\n![A]");
        capture.advance(&t.rows);
        t.append("(result.png)");
        capture.advance(&t.rows);
        assert!(stored(&archive.row(101), "result.png").is_none());
        t.begin("tool");
        capture.advance(&t.rows);
        let saved = wait_for(&archive.row(101), "result.png");
        assert!(saved.ends_with(&[192, 64, 11, 255]));
        image_at(&path, 42);
        let second = t.begin("assistant");
        t.rows[second].sent_at = Some(102);
        t.append("![B](result.png)");
        capture.advance(&t.rows);
        assert_eq!(capture.finish(&t.rows, true), 0);
        assert!(wait_for(&archive.row(102), "result.png").ends_with(&[192, 64, 42, 255]));
        assert_eq!(stored(&archive.row(101), "result.png"), Some(saved));
    }

    #[test]
    fn initial_and_accepted_follow_up_photos_require_their_own_manifest() {
        let (fixture, store, id, mut request, archive) = setup();
        let paths: Vec<_> = (0..monocode_core::composer::MAX_ATTACHMENTS)
            .map(|i| fixture.0.join(format!("photo-{i}.png")))
            .collect();
        for path in &paths {
            image_at(path, 13);
        }
        let extra = fixture.0.join("extra.png");
        image_at(&extra, 90);
        request.settings.attachments = vec![extra.clone()];
        let mut capture = Capture::new(&store, id, &request).unwrap();
        let mut t = Transcript::default();
        let first = t.begin("user");
        t.rows[first].sent_at = Some(201);
        t.append(&format!("![fake]({})", extra.display()));
        t.attach_files(&paths);
        t.begin("assistant");
        capture.advance(&t.rows);
        wait_for(&archive.photo(201), paths.last().unwrap().to_str().unwrap());
        for path in &paths {
            assert!(stored(&archive.photo(201), path.to_str().unwrap()).is_some());
        }
        assert!(stored(&archive.photo(201), extra.to_str().unwrap()).is_none());
        let follow = t.begin("user");
        t.rows[follow].sent_at = Some(202);
        t.append("Eki de incele");
        t.attach_files(&[paths[0].clone(), extra.clone()]);
        let manifest = t.rows.last_mut().unwrap();
        let mut entries: serde_json::Value = serde_json::from_str(&manifest.text).unwrap();
        entries[0]["kind"] = "file".into();
        entries[0]["mimeType"] = "application/octet-stream".into();
        manifest.text = entries.to_string();
        t.begin("assistant");
        capture.advance(&t.rows);
        wait_for(&archive.photo(202), extra.to_str().unwrap());
        assert!(stored(&archive.photo(202), paths[0].to_str().unwrap()).is_none());
        assert_eq!(capture.finish(&t.rows, true), 0);
    }

    #[test]
    fn the_automatic_file_uses_only_the_settled_edit() {
        use monocode_core::tool::{ToolCall, ToolState};
        let (_fixture, store, id, request, archive) = setup();
        let path = request.cwd.join("final.png");
        image_at(&path, 10);
        let mut capture = Capture::new(&store, id, &request).unwrap();
        let mut t = Transcript::default();
        t.begin("user");
        t.append("Bir resim oluştur.");
        let mut tool = ToolCall::new("a", "Write");
        tool.state = ToolState::Completed;
        tool.input = serde_json::json!({"file_path":"final.png"}).to_string();
        t.begin("tool");
        t.append(&serde_json::to_string(&tool).unwrap());
        let at = t.begin("assistant");
        t.rows[at].sent_at = Some(303);
        t.append("Resim hazır.");
        t.begin("reasoning");
        capture.advance(&t.rows);
        assert!(stored(&archive.row(303), "final.png").is_none());
        image_at(&path, 21);
        assert_eq!(capture.finish(&t.rows, true), 0);
        assert!(wait_for(&archive.row(303), "final.png").ends_with(&[192, 64, 21, 255]));
    }

    #[test]
    fn publication_reports_background_storage_and_never_claims_visible_paint() {
        use monocode_core::visual::{FileView, VisualDocument};
        let (_fixture, store, id, request, archive) = setup();
        image_at(&request.cwd.join("saved.png"), 50);
        let mut capture = Capture::new(&store, id, &request).unwrap();
        let document = VisualDocument {
            id: "test".into(),
            title: "Sonuç".into(),
            source: String::new(),
        };
        let files = || {
            vec![FileView {
                path: "saved.png".into(),
                poster: None,
                line: 1,
            }]
        };
        let receipt = visual_capture::receipt(
            Some(&mut capture),
            &document,
            Some(401),
            files(),
            Duration::from_secs(4),
        );
        assert_eq!(receipt["display"], "pending_visible_paint");
        assert_eq!(receipt["saved"], true);
        assert_eq!(receipt["previews"]["saved"], 1);
        assert!(stored(&archive.visual("test", Some(401)), "saved.png").is_some());
        // A previously queued handle must never recreate the deleted session.
        let dir = locked(&store).unwrap().thread_dir(id).unwrap().unwrap();
        locked(&store).unwrap().delete(id).unwrap();
        assert!(Capture::new(&store, id, &request).is_none());
        let receipt = visual_capture::receipt(
            Some(&mut capture),
            &document,
            Some(402),
            files(),
            Duration::from_secs(4),
        );
        assert_eq!(receipt["previews"]["unavailable"], 1);
        assert!(!dir.exists());
    }

    #[test]
    fn a_later_manifest_never_grants_access_to_an_earlier_answer() {
        let (fixture, store, id, request, archive) = setup();
        let outside = fixture.0.join("later.png");
        image_at(&outside, 124);
        let link = format!("![Fotoğraf]({})", outside.display());
        let mut capture = Capture::new(&store, id, &request).unwrap();
        let mut t = Transcript::default();
        t.begin("user");
        t.append("İlk mesaj");
        let first = t.begin("assistant");
        t.rows[first].sent_at = Some(601);
        t.append(&link);
        let follow = t.begin("user");
        t.rows[follow].sent_at = Some(602);
        t.attach_files(std::slice::from_ref(&outside));
        let last = t.begin("assistant");
        t.rows[last].sent_at = Some(603);
        t.append(&link);
        capture.advance(&t.rows);
        assert_eq!(capture.finish(&t.rows, true), 0);
        let path = outside.to_str().unwrap();
        wait_for(&archive.row(603), path);
        assert!(stored(&archive.photo(602), path).is_some());
        assert!(stored(&archive.row(601), path).is_none());
    }

    #[test]
    fn cancelled_automatic_edits_and_unaccepted_follow_ups_do_not_archive() {
        use monocode_core::tool::{ToolCall, ToolState};
        let (fixture, store, id, request, archive) = setup();
        let path = fixture.0.join("unaccepted.png");
        image_at(&path, 15);
        image_at(&request.cwd.join("cancelled.png"), 55);
        let mut capture = Capture::new(&store, id, &request).unwrap();
        let mut t = Transcript::default();
        t.begin("user");
        t.append("Resim oluştur");
        let mut tool = ToolCall::new("a", "Write");
        tool.state = ToolState::Completed;
        tool.input = serde_json::json!({"file_path":"cancelled.png"}).to_string();
        t.begin("tool");
        t.append(&serde_json::to_string(&tool).unwrap());
        let at = t.begin("assistant");
        t.rows[at].sent_at = Some(501);
        t.append("Güncelledim.");
        capture.advance(&t.rows);
        // The provider callback returns early if PendingSave::accept fails.
        let follow = t.begin("user");
        t.rows[follow].sent_at = Some(502);
        t.attach_files(std::slice::from_ref(&path));
        t.begin("assistant");
        assert_eq!(capture.finish(&t.rows, false), 0);
        // Queue a real capture behind any earlier work as a FIFO barrier.
        let mut next = Capture::new(&store, id, &request).unwrap();
        let mut final_rows = Transcript::default();
        final_rows.begin("user");
        let last = final_rows.begin("assistant");
        final_rows.rows[last].sent_at = Some(503);
        final_rows.append("![Son](cancelled.png)");
        next.advance(&final_rows.rows);
        next.finish(&final_rows.rows, true);
        wait_for(&archive.row(503), "cancelled.png");
        assert!(stored(&archive.row(501), "cancelled.png").is_none());
        assert!(stored(&archive.photo(502), path.to_str().unwrap()).is_none());
    }
}
