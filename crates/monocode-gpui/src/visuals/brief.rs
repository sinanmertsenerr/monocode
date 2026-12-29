//! Focus mode and the explicit listen action share the same short, local text.
use super::{Node, VisualView};
use gpui::Context;

mod prose;
mod semantic;
pub(super) use semantic::Analysis;
#[cfg(test)]
mod tests;
#[cfg(target_os = "macos")]
mod voice;

impl VisualView {
    pub(crate) const ANSWER_BYTES: usize = 6 * 1024;
}

/// Empty means there is no suitable prose. Don't narrate the file or code.
pub(super) fn summary(answer: &str, tree: &Node) -> String {
    let mut picks = prose::Picks::default();
    picks.answer(answer);
    if picks.is_empty() {
        picks.visual(tree);
    }
    picks.finish()
}

#[derive(Default)]
pub(super) struct Speech {
    #[cfg(target_os = "macos")]
    playback: Option<voice::Playback>,
    error: Option<&'static str>,
}

impl Speech {
    pub(super) fn available() -> bool {
        cfg!(target_os = "macos")
    }

    pub(super) fn playing(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.playback.is_some();
        #[cfg(not(target_os = "macos"))]
        false
    }

    pub(super) fn error(&self) -> Option<&'static str> {
        self.error
    }

    pub(super) fn stop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.playback = None;
        }
        self.error = None;
    }

    pub(super) fn toggle(&mut self, text: &str, cx: &mut Context<VisualView>) {
        if self.playing() {
            self.stop();
        } else if !Self::available() {
            self.error = Some("Sesli özet yalnızca macOS’ta kullanılabilir.");
        } else if !prose::readable(text) {
            self.error = Some("Okunabilecek kısa bir özet yok.");
        } else {
            self.error = None;
            #[cfg(target_os = "macos")]
            {
                self.playback = Some(voice::Playback::start(text.to_owned(), cx));
            }
        }
        cx.emit(super::VisualChanged);
        cx.notify();
    }
}
