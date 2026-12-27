//! Local macOS speech synthesis session.
//!
//! One session-wide engine behind the shared `Command::Speak` /
//! `Command::StopSpeaking` verbs: an `AVSpeechSynthesizer` driven through
//! raw objc2 messaging (the video.rs AVKit linking precedent — no new
//! dependency), with session-only state (speaking tab, rate). Stopping is
//! convergence-tested from three sources: the Stop Speaking command,
//! closing the speaking tab, and closing the window / quitting. Nothing is
//! persisted, no text is ever logged, and the system voices are used as
//! installed — nothing is ever downloaded. Under `cfg(test)` the engine is
//! a recording fixture, so windowed dispatch tests prove the sourcing and
//! stop paths without synthesizing audio.
//!
//! PDF page text is extracted through PDFKit (`PDFPage.string`), the same
//! library the print bridge loads documents with — deliberately not
//! pdfium, whose library bindings must stay single-instance (#443).

use omni_core::speech::{DEFAULT_SPEECH_RATE, RATE_STEP, clamp_speech_rate, step_speech_rate};

#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
mod native {
    //! The raw AVFAudio bridge. GPUI-free — the workspace dispatch calls
    //! this module's plain-Rust API and this module talks to the engine.

    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    // AVSpeechSynthesizer and friends live in the AVFAudio framework (the
    // video.rs precedent links its sibling frameworks the same way).
    #[link(name = "AVFAudio", kind = "framework")]
    unsafe extern "C" {}

    /// SAFETY: the selector returns an autoreleased object (+0) or nil.
    unsafe fn retained_autoreleased(ptr: *mut AnyObject) -> Option<Retained<AnyObject>> {
        // SAFETY: caller guarantees a `+0` autoreleased return.
        unsafe { Retained::retain_autoreleased(ptr) }
    }

    /// One live synthesizer. Dropping it releases the engine; playback
    /// stops because the last utterance reference goes with it and the
    /// session stop always issues an explicit `stopSpeakingAtBoundary:`.
    pub(super) struct SpeechEngine {
        synthesizer: Retained<AnyObject>,
    }

    impl SpeechEngine {
        /// Create the engine. `None` only when the runtime cannot provide
        /// the class (never on a supported macOS host).
        pub(super) fn new() -> Option<Self> {
            // SAFETY: `+new` returns an owned AVSpeechSynthesizer.
            let synthesizer: Retained<AnyObject> =
                unsafe { msg_send![class!(AVSpeechSynthesizer), new] };
            Some(Self { synthesizer })
        }

        /// Speak `text` at `rate` with the default system voice (system
        /// voices only — nothing is ever downloaded). Replaces any
        /// in-flight utterance.
        pub(super) fn speak(&self, text: &str, rate: f32) {
            // SAFETY: plain factory/property selectors; the utterance and
            // voice are `+0` autoreleased returns, `nil` voice means the
            // system default.
            unsafe {
                let ns_text = objc2_foundation::NSString::from_str(text);
                let utterance_ptr: *mut AnyObject = msg_send![class!(AVSpeechUtterance),
                    speechUtteranceWithString: &*ns_text];
                let Some(utterance) = retained_autoreleased(utterance_ptr) else {
                    return;
                };
                let _: () = msg_send![&*utterance, setRate: rate];
                let _: () = msg_send![&*self.synthesizer, speakUtterance: &*utterance];
            }
        }

        /// Halt playback immediately (word boundary 0 =
        /// `AVSpeechBoundaryImmediate`).
        pub(super) fn stop(&self) {
            // SAFETY: the boundary enum value is a plain usize to the bridge.
            unsafe {
                let _: () = msg_send![&*self.synthesizer, stopSpeakingAtBoundary: 0usize];
            }
        }
    }

    /// The active PDF page's text, read through PDFKit — the print bridge's
    /// document loader, kept clear of the pdfium viewer worker's
    /// single-instance library bindings. Main-thread only (PDFKit classes
    /// are MainThreadOnly); callers run this from a deferred task.
    pub(super) fn pdf_page_text(path: &std::path::Path, page: u32) -> Option<String> {
        use objc2_foundation::NSString;
        let mtm = objc2::MainThreadMarker::new()?;
        let url = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(
            path.to_string_lossy().as_ref(),
        ));
        // SAFETY: `initWithURL:` consumes the allocation; nil on failure.
        let allocated = mtm.alloc::<objc2_pdf_kit::PDFDocument>();
        let document = unsafe { objc2_pdf_kit::PDFDocument::initWithURL(allocated, &url) }?;
        let count = unsafe { document.pageCount() };
        let index = usize::try_from(page)
            .unwrap_or(0)
            .min(count.saturating_sub(1));
        let page = unsafe { document.pageAtIndex(index) }?;
        let string = unsafe { page.string() }?;
        Some(string.to_string())
    }
}

/// Non-macOS builds compile the same session shape with an inert engine;
/// the dispatch layer reports speech as unavailable there.
#[cfg(not(target_os = "macos"))]
mod native {
    pub(super) struct SpeechEngine;

    impl SpeechEngine {
        pub(super) fn new() -> Option<Self> {
            None
        }

        pub(super) fn speak(&self, _text: &str, _rate: f32) {}

        pub(super) fn stop(&self) {}
    }

    pub(super) fn pdf_page_text(_path: &std::path::Path, _page: u32) -> Option<String> {
        None
    }
}

/// Session-only playback state: the engine handle, which tab is speaking
/// and at what rate, plus the last utterance so a rate step can restart
/// audibly. Thread-local because GPUI dispatch runs on the main thread,
/// where all of this must live anyway.
struct SpeechSession {
    // Tests record calls instead of driving an engine.
    #[cfg_attr(test, allow(dead_code))]
    engine: Option<native::SpeechEngine>,
    speaking_tab: Option<omni_core::Id>,
    rate: f32,
    last_text: Option<String>,
}

thread_local! {
    static SESSION: std::cell::RefCell<SpeechSession> = std::cell::RefCell::new(SpeechSession {
        engine: None,
        speaking_tab: None,
        rate: DEFAULT_SPEECH_RATE,
        last_text: None,
    });
}

/// The session-only speaking rate; clamped on every read.
pub(crate) fn current_rate() -> f32 {
    clamp_speech_rate(SESSION.with_borrow(|s| s.rate))
}

/// Which tab's speech is live, if any. Session-only — never persisted.
pub(crate) fn speaking_tab() -> Option<omni_core::Id> {
    SESSION.with_borrow(|s| s.speaking_tab)
}

/// Start (or replace) the utterance for `tab`. An empty string is a no-op.
/// The rate rides the session value; a new engine is created lazily so a
/// test or non-macOS run never touches AVFAudio.
pub(crate) fn start_speaking(tab: omni_core::Id, text: &str) {
    if text.is_empty() {
        return;
    }
    #[cfg(test)]
    {
        fixture::record(text, current_rate(), tab);
        SESSION.with_borrow_mut(|s| {
            s.speaking_tab = Some(tab);
            s.last_text = Some(text.to_owned());
        });
    }
    #[cfg(not(test))]
    SESSION.with_borrow_mut(|s| {
        let engine = s.engine.get_or_insert_with(|| {
            native::SpeechEngine::new().expect("AVSpeechSynthesizer unavailable")
        });
        engine.stop();
        engine.speak(text, s.rate);
        s.speaking_tab = Some(tab);
        s.last_text = Some(text.to_owned());
    });
}

/// Halt playback immediately and forget the speaking tab.
pub(crate) fn stop_speaking() {
    #[cfg(test)]
    fixture::record_stop();
    SESSION.with_borrow_mut(|s| {
        #[cfg(not(test))]
        if let Some(engine) = &s.engine {
            engine.stop();
        }
        s.speaking_tab = None;
        s.last_text = None;
    });
}

/// Step the session rate (positive faster, negative slower) and restart
/// the current utterance from its stored text so the step is heard
/// immediately. Returns the new rate.
pub(crate) fn step_rate(delta: f32) -> f32 {
    let restart = SESSION.with_borrow_mut(|s| {
        s.rate = step_speech_rate(s.rate, delta);
        s.last_text.clone()
    });
    if let Some(text) = restart {
        let tab = speaking_tab();
        if let Some(tab) = tab {
            start_speaking(tab, &text);
        }
    }
    current_rate()
}

/// Tab close convergence: stop when the closing tab is the one speaking.
pub(crate) fn note_tab_closed(tab: omni_core::Id) {
    if speaking_tab() == Some(tab) {
        stop_speaking();
    }
}

/// The active PDF page's text for speaking (PDFKit, main thread). Under
/// `cfg(test)` the extraction is a recording fixture: PDFKit classes are
/// MainThreadOnly and the GPUI test harness runs off the main thread, so
/// the real extraction is exercised manually (the print bridge's loader),
/// while windowed tests pin the dispatch → page → session plumbing.
pub(crate) fn pdf_page_text(path: &std::path::Path, page: u32) -> Option<String> {
    #[cfg(test)]
    {
        pdf_fixture::record(path, page);
        return pdf_fixture::response(page);
    }
    #[cfg(not(test))]
    native::pdf_page_text(path, page)
}

#[cfg(test)]
pub(crate) mod pdf_fixture {
    thread_local! {
        static CALLS: std::cell::RefCell<Vec<(std::path::PathBuf, u32)>> =
            const { std::cell::RefCell::new(Vec::new()) };
        static RESPONSES: std::cell::RefCell<Vec<(u32, String)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    pub(crate) fn reset() {
        CALLS.with_borrow_mut(Vec::clear);
        RESPONSES.with_borrow_mut(Vec::clear);
    }

    pub(crate) fn record(path: &std::path::Path, page: u32) {
        CALLS.with_borrow_mut(|v| v.push((path.to_owned(), page)));
    }

    pub(crate) fn calls() -> Vec<(std::path::PathBuf, u32)> {
        CALLS.with_borrow(Vec::clone)
    }

    /// Script the page → text answer the dispatch's deferred extraction sees.
    pub(crate) fn respond(page: u32, text: &str) {
        RESPONSES.with_borrow_mut(|m| {
            m.retain(|(p, _)| *p != page);
            m.push((page, text.to_owned()));
        });
    }

    pub(crate) fn response(page: u32) -> Option<String> {
        RESPONSES.with_borrow(|m| {
            m.iter()
                .find(|(p, _)| *p == page)
                .map(|(_, text)| text.clone())
        })
    }
}

/// The one-keyboard-step deltas the rate commands dispatch.
pub(crate) const FASTER: f32 = RATE_STEP;
pub(crate) const SLOWER: f32 = -RATE_STEP;

#[cfg(test)]
pub(crate) mod fixture {
    //! Recording fixture for windowed dispatch tests: the engine calls are
    //! intercepted in the session accessors' `#[cfg(test)]` shims below.

    #[derive(Debug, Clone, PartialEq)]
    pub(crate) struct Utterance {
        pub(crate) text: String,
        pub(crate) rate: f32,
        pub(crate) tab: omni_core::Id,
    }

    thread_local! {
        // Thread-local, not static: unit tests and GPUI windowed tests all
        // run their dispatch on the spawning thread, and parallel plain
        // tests must never see each other's utterances.
        static UTTERANCES: std::cell::RefCell<Vec<Utterance>> =
            const { std::cell::RefCell::new(Vec::new()) };
        static STOPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(crate) fn reset() {
        UTTERANCES.with_borrow_mut(Vec::clear);
        STOPS.set(0);
        super::SESSION.with_borrow_mut(|s| {
            s.speaking_tab = None;
            s.last_text = None;
            s.rate = super::DEFAULT_SPEECH_RATE;
        });
    }

    pub(crate) fn utterances() -> Vec<Utterance> {
        UTTERANCES.with_borrow(Vec::clone)
    }

    pub(crate) fn stops() -> usize {
        STOPS.get()
    }

    pub(crate) fn record(text: &str, rate: f32, tab: omni_core::Id) {
        UTTERANCES.with_borrow_mut(|v| {
            v.push(Utterance {
                text: text.to_owned(),
                rate,
                tab,
            })
        });
    }

    pub(crate) fn record_stop() {
        STOPS.set(STOPS.get() + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: u64) -> omni_core::Id {
        id
    }

    #[test]
    fn empty_text_never_starts_a_session() {
        fixture::reset();
        start_speaking(tab(1), "");
        assert!(fixture::utterances().is_empty());
        assert_eq!(speaking_tab(), None);
    }

    #[test]
    fn start_and_stop_track_the_session_tab() {
        fixture::reset();
        start_speaking(tab(7), "hello world");
        assert_eq!(speaking_tab(), Some(tab(7)));
        assert_eq!(fixture::utterances().len(), 1);
        assert_eq!(fixture::utterances()[0].text, "hello world");
        assert_eq!(fixture::utterances()[0].rate, DEFAULT_SPEECH_RATE);

        stop_speaking();
        assert_eq!(speaking_tab(), None);
        assert_eq!(fixture::stops(), 1);
    }

    #[test]
    fn a_new_utterance_replaces_the_running_one() {
        fixture::reset();
        start_speaking(tab(1), "first");
        start_speaking(tab(2), "second");
        assert_eq!(speaking_tab(), Some(tab(2)));
        let spoken: Vec<_> = fixture::utterances()
            .iter()
            .map(|u| u.text.clone())
            .collect();
        assert_eq!(spoken, vec!["first", "second"]);
    }

    #[test]
    fn closing_the_speaking_tab_stops_playback() {
        fixture::reset();
        start_speaking(tab(5), "chapter text");
        note_tab_closed(tab(6));
        assert_eq!(speaking_tab(), Some(tab(5)), "another tab's close is inert");
        note_tab_closed(tab(5));
        assert_eq!(speaking_tab(), None);
        assert_eq!(fixture::stops(), 1);
    }

    #[test]
    fn rate_steps_are_session_only_and_restart_the_utterance() {
        fixture::reset();
        assert_eq!(current_rate(), DEFAULT_SPEECH_RATE);
        start_speaking(tab(3), "spoken");
        let rate = step_rate(FASTER);
        assert_eq!(rate, DEFAULT_SPEECH_RATE + RATE_STEP);
        let spoken = fixture::utterances();
        let last = spoken.last().expect("restarted");
        assert_eq!(last.text, "spoken");
        assert_eq!(last.rate, DEFAULT_SPEECH_RATE + RATE_STEP);
        // Slower steps back down; the bounds still clamp.
        assert_eq!(step_rate(SLOWER), DEFAULT_SPEECH_RATE);
        assert_eq!(step_rate(SLOWER * 100.0), 0.0);
        assert!(step_rate(FASTER * 100.0) <= omni_core::speech::MAX_SPEECH_RATE);
    }
}
