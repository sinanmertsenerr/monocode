use super::*;

const VOICES: &str = "Bad News           en_US    # Hello
Yelda (Geliştirilmiş) tr-TR    # Merhaba
Samantha           en_US    # Hello";

#[test]
fn chooses_installed_locale_including_names_with_spaces() {
    for text in [
        "İşlem bitti.",
        "Rapor hazır.",
        "Testler tamam.",
        "Tamam.",
        "Not: Testler tamam.",
    ] {
        assert_eq!(choose(VOICES, text), Ok("Yelda (Geliştirilmiş)"));
    }
    for text in [
        "Tests passed.",
        "The report is ready.",
        "The İstanbul report is ready.",
        "Upload complete.",
        "Latency decreased by 10%.",
        "Warning: do not deploy.",
    ] {
        assert_eq!(choose(VOICES, text), Ok("Samantha"));
    }
}

#[test]
fn missing_turkish_voice_does_not_use_an_unrelated_system_default() {
    let voices = "Name en_US # Example mentioning Yelda tr_TR";
    assert!(
        choose(voices, "Güncelleme hazır.")
            .unwrap_err()
            .contains("Türkçe")
    );
    assert!(choose("Yelda tr_TR # Merhaba", "The report is ready.").is_err());
}

#[test]
fn speech_uses_only_stdin_for_the_text() {
    let command = speak_command("Yelda");
    assert_eq!(command.get_program(), "/usr/bin/say");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["-v", "Yelda", "-r", "155", "-f", "-"]
    );
}

#[test]
fn pipe_round_trips_turkish_and_reports_nonzero_exit_without_audio() {
    let dispatcher = std::sync::Arc::new(gpui::ThreadedDispatcher::new());
    let executor = BackgroundExecutor::new(dispatcher.clone());
    let foreground = gpui::ForegroundExecutor::new(dispatcher);
    let owner = Rc::new(RefCell::new(None));
    let slot = Rc::downgrade(&owner);
    let mut echo = Command::new("/bin/cat");
    echo.stdin(Stdio::piped()).stdout(Stdio::piped());
    let text = "-o özel bir seçenek değil. İşlem bitti.";
    let output = foreground.block_on(run(echo, Some(text), &slot, &executor, 2));
    assert_eq!(output.as_deref(), Ok(text));
    let failed = Command::new("/usr/bin/false");
    assert!(
        foreground
            .block_on(run(failed, None, &slot, &executor, 2))
            .is_err()
    );
}

#[gpui::test]
fn switching_views_stops_the_old_process_and_release_cancels_the_new_one(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::AppContext;
    let first = cx.new(VisualView::empty);
    let second = cx.new(VisualView::empty);
    let mut cat = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut pipe = cat.stdin.take().unwrap();
    first.update(cx, |view, cx| {
        let playback = Playback::schedule(cx, async |_, _| std::future::pending().await);
        playback.process.replace(Some(Process(cat)));
        view.speech.playback = Some(playback);
    });
    pipe.write_all(b"alive").unwrap();
    let current = second.update(cx, |view, cx| {
        let playback = Playback::schedule(cx, async |_, _| std::future::pending().await);
        let current = Rc::downgrade(&playback.process);
        view.speech.playback = Some(playback);
        current
    });
    assert!(!first.update(cx, |view, _| view.speech.playing()));
    assert!(pipe.write_all(b"stopped").is_err());
    assert!(current.upgrade().is_some());
    cx.update(|_| drop(second));
    cx.run_until_parked();
    assert!(current.upgrade().is_none());
}

#[gpui::test]
fn failure_is_visible_and_a_stop_clears_it(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;
    let view = cx.new(VisualView::empty);
    view.update(cx, |view, cx| {
        view.speech.playback = Some(Playback::schedule(cx, async |_, _| Err(NO_TURKISH)));
    });
    cx.run_until_parked();
    view.update(cx, |view, _| {
        assert!(!view.speech.playing());
        assert_eq!(view.speech.error(), Some(NO_TURKISH));
        view.speech.stop();
        assert_eq!(view.speech.error(), None);
    });
}

#[gpui::test]
fn invalid_input_is_rejected_and_a_second_click_cancels_pending_playback(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::AppContext;
    let view = cx.new(VisualView::empty);
    view.update(cx, |view, cx| {
        view.speech.toggle("", cx);
        assert!(view.speech.error().is_some());
        assert!(!view.speech.playing());
        view.speech.playback = Some(Playback::schedule(cx, async |_, _| Err(FAILED)));
        view.speech.toggle("Rapor hazır.", cx);
    });
    cx.run_until_parked();
    view.update(cx, |view, _| {
        assert!(!view.speech.playing());
        assert!(view.speech.error().is_none());
    });
}
