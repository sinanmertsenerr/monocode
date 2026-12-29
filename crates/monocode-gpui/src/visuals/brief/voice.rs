//! User-initiated macOS speech. Only installed voice names reach argv.
use super::VisualView;
use gpui::{BackgroundExecutor, Context, Global, Task, WeakEntity};
use std::{
    cell::RefCell,
    io::{Read, Write},
    process::{Child, Command, Stdio},
    rc::{Rc, Weak},
    time::Duration,
};

const SAY: &str = "/usr/bin/say";
const FAILED: &str = "Sesli özet okunamadı. Sistem seslerini kontrol et.";
const NO_TURKISH: &str = "Türkçe ses bulunamadı. Sistem Ayarları’ndan Türkçe bir ses ekle.";

fn english(text: &str) -> bool {
    // A Turkish place name can occur in an English sentence. Favor Turkish
    // on a tie and don't mistake the Turkish heading "Not" for a negation.
    const ENGLISH: &str = "the this that is are was were has have you your of with before by \
        after and to do warning caution tests passed failed ready done fixed saved \
        complete completed updated added removed cleared applied increased decreased reduced";
    let mut score = 0;
    for word in text
        .split(|c: char| !c.is_alphabetic())
        .filter(|s| !s.is_empty())
    {
        if word.contains(['ş', 'Ş', 'ğ', 'Ğ', 'ç', 'Ç', 'ı', 'İ', 'ö', 'Ö', 'ü', 'Ü']) {
            score -= 1;
        } else if ENGLISH
            .split_ascii_whitespace()
            .any(|s| s.eq_ignore_ascii_case(word))
        {
            score += 1;
        }
    }
    score > 0
}

fn choose<'a>(voices: &'a str, text: &str) -> Result<&'a str, &'static str> {
    let (lang, missing) = if english(text) {
        ("en", "İngilizce sistem sesi bulunamadı.")
    } else {
        ("tr", NO_TURKISH)
    };
    voices
        .lines()
        .filter_map(|line| {
            // Names may have spaces, including a localized, parenthesized region.
            let fields = line.split('#').next()?.trim();
            let (name, locale) = fields.rsplit_once(char::is_whitespace)?;
            let name = name.trim();
            (!name.is_empty() && locale.split(['_', '-']).next() == Some(lang)).then_some(name)
        })
        .min_by_key(|name| match *name {
            "Yelda" | "Samantha" => 0,
            "Daniel" | "Karen" | "Moira" => 1,
            _ => 2,
        })
        .ok_or(missing)
}

fn speak_command(voice: &str) -> Command {
    let mut command = Command::new(SAY);
    command
        .args(["-v", voice, "-r", "155", "-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// One owner across windows. Never retain an offscreen view to finish speech.
struct Owner(WeakEntity<VisualView>);
impl Global for Owner {}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Only the view owns the child. Cancelling during voice lookup, or while a
// spawn is in flight, must not allow text to reach a stale child's stdin.
type Slot = Weak<RefCell<Option<Process>>>;
pub(super) struct Playback {
    process: Rc<RefCell<Option<Process>>>,
    _task: Task<()>,
}

impl Playback {
    pub(super) fn start(text: String, cx: &mut Context<VisualView>) -> Self {
        Self::schedule(cx, async move |slot, executor| {
            listen(&text, slot, executor).await
        })
    }

    fn schedule(
        cx: &mut Context<VisualView>,
        job: impl AsyncFnOnce(&Slot, &BackgroundExecutor) -> Result<(), &'static str> + 'static,
    ) -> Self {
        if let Some(previous) = cx.try_global::<Owner>().map(|o| o.0.clone())
            && previous.entity_id() != cx.entity_id()
        {
            let _ = previous.update(cx, |view, cx| {
                if view.speech.playing() {
                    view.speech.stop();
                    view.changed(cx);
                }
            });
        }
        let owner = Owner(cx.weak_entity());
        cx.set_global(owner);
        let process = Rc::new(RefCell::new(None));
        let slot = Rc::downgrade(&process);
        let task = cx.spawn(async move |view, cx| {
            let result = job(&slot, cx.background_executor()).await;
            let _ = view.update(cx, |view, cx| {
                if view
                    .speech
                    .playback
                    .as_ref()
                    .is_some_and(|current| slot.ptr_eq(&Rc::downgrade(&current.process)))
                {
                    view.speech.stop();
                    view.speech.error = result.err();
                    view.changed(cx);
                }
            });
        });
        Self {
            process,
            _task: task,
        }
    }
}

async fn listen(
    text: &str,
    slot: &Slot,
    executor: &BackgroundExecutor,
) -> Result<(), &'static str> {
    let mut list = Command::new(SAY);
    list.args(["-v", "?"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let voices = run(list, None, slot, executor, 4).await?;
    let voice = choose(&voices, text)?;
    run(speak_command(voice), Some(text), slot, executor, 16).await?;
    Ok(())
}

async fn run(
    mut command: Command,
    text: Option<&str>,
    slot: &Slot,
    executor: &BackgroundExecutor,
    seconds: u64,
) -> Result<String, &'static str> {
    let mut process = executor
        .spawn(async move { command.spawn().map(Process) })
        .await
        .map_err(|_| FAILED)?;
    // Drain the list as the child writes it, even on systems with many voices.
    let output = process.0.stdout.take().map(|stdout| {
        executor.spawn(async move {
            let mut list = String::new();
            stdout
                .take(128 * 1024)
                .read_to_string(&mut list)
                .map(|_| list)
        })
    });
    let stdin = process.0.stdin.take();
    slot.upgrade().ok_or(FAILED)?.replace(Some(process));
    if let Some(text) = text {
        // At most 210 characters, well inside a pipe buffer. Drop stdin for EOF.
        stdin
            .ok_or(FAILED)?
            .write_all(text.as_bytes())
            .map_err(|_| FAILED)?;
    }
    let deadline = executor.now() + Duration::from_secs(seconds);
    loop {
        let status = slot
            .upgrade()
            .ok_or(FAILED)?
            .borrow_mut()
            .as_mut()
            .ok_or(FAILED)?
            .0
            .try_wait()
            .map_err(|_| FAILED)?;
        match status {
            Some(status) if status.success() => break,
            None if executor.now() < deadline => executor.timer(Duration::from_millis(60)).await,
            None => return Err("Sesli özet zaman aşımına uğradı."),
            _ => return Err(FAILED),
        }
    }
    match output {
        Some(output) => output.await.map_err(|_| FAILED),
        None => Ok(String::new()),
    }
}

#[cfg(test)]
#[path = "voice_tests.rs"]
mod tests;
