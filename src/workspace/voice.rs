//! Dictation into the composer: one helper session at a time, for the thread
//! whose composer is shown. The words are written in one edit when it ends.

use super::*;
use crate::voice::{Probe, VoiceError, VoiceEvent, VoiceSession, dictation::Dictation, probe};
use gpui_component::RopeExt as _;
use std::collections::VecDeque;

/// Level readings kept for the waveform (wide enough to span full composer width).
const LEVELS: usize = 180;
/// How long `NothingHeard` and `Failed` stay up.
const NOTICE_FOR: Duration = Duration::from_secs(4);
/// How long a stopped Apple Speech helper gets to send its last words and `done`.
const DONE_WAIT: Duration = Duration::from_secs(2);
/// Batch local models and two-stage refine passes (e.g. Parakeet -> Qwen3-ASR)
/// can take several seconds after stop, especially on the first warm-up.
const HANDY_DONE_WAIT: Duration = Duration::from_secs(25);
/// At most one repaint per frame for level readings alone.
const REPAINT: Duration = Duration::from_millis(16);
/// A recording ends on its own after this, as a tick.
pub(crate) const VOICE_CAP: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VoicePhase {
    Preparing,
    Listening,
    Finishing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VoiceNotice {
    NothingHeard,
    MicDenied,
    SpeechDenied,
    Failed,
}

pub(crate) struct VoiceState {
    /// The thread's id, and its composer, which may stop being the one shown.
    pub(crate) thread: usize,
    composer: Entity<InputState>,
    /// The composer's text when recording began; the saved range is into it.
    original: SharedString,
    pub(crate) session: VoiceSession,
    pub(crate) dictation: Dictation,
    pub(crate) phase: VoicePhase,
    pub(crate) preparing_progress: Option<f32>,
    pub(crate) using_handy: bool,
    /// Reached Listening; stopped before it, silence is not news.
    listened: bool,
    pub(crate) started: Instant,
    pub(crate) levels: VecDeque<f32>,
    generation: u64,
    painted: Instant,
    _cap: Task<()>,
}

impl Workspace {
    /// Whether the helper can run here. The first call probes it in the
    /// background; until it answers, this is false.
    pub(crate) fn voice_available(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some((helper, answer)) = &self.voice_probe
            && *helper == self.voice_helper
        {
            return answer.unwrap_or(false);
        }
        let Some(helper) = self.voice_helper.clone() else {
            self.voice_probe = Some((None, Some(false)));
            return false;
        };
        self.voice_probe = Some((Some(helper.clone()), None));
        cx.spawn(async move |this, cx| {
            let path = helper.clone();
            let ok = cx
                .background_executor()
                .spawn(async move { probe(&path) == Probe::Available })
                .await;
            let _ = this.update(cx, |s, cx| {
                if let Some((Some(probed), answer)) = &mut s.voice_probe
                    && *probed == helper
                {
                    *answer = Some(ok);
                    cx.notify();
                }
            });
        })
        .detach();
        false
    }

    /// ⌃Space or the mic: start, or finish what is recording. While the last
    /// words settle, it does nothing.
    pub(crate) fn toggle_voice(&mut self, _: &ToggleVoice, window: &mut Window, cx: &mut Context<Self>) {
        match self.voice.as_ref().map(|v| v.phase) {
            Some(VoicePhase::Finishing) => {}
            Some(_) => self.finish_voice(cx),
            None => self.start_voice(window, cx),
        }
    }

    /// Whether the thread shown has a recording; another thread's may still be finishing.
    pub(super) fn voice_shown(&self) -> bool {
        self.current_thread().and_then(|t| self.voice_on(t.id)).is_some()
    }

    /// Escape while recording drops the words; otherwise the key goes on.
    pub(crate) fn cancel_voice_action(&mut self, _: &CancelVoice, _: &mut Window, cx: &mut Context<Self>) {
        if self.voice_shown() {
            self.cancel_voice(cx);
        } else {
            cx.propagate();
        }
    }

    fn voice_project_vocab(&self) -> Vec<String> {
        let mut vocab = Vec::new();
        let proj_name = self.current_project().name.trim();
        if !proj_name.is_empty() && proj_name != "Chats" {
            vocab.push(proj_name.to_string());
        }
        if let Some(index) = &self.mention_index {
            for item in &index.items {
                let label = item.label.trim();
                let distinctive = label.contains(['.', '_', '-', '/'])
                    || label.chars().skip(1).any(char::is_uppercase);
                if label.len() >= 4 && label.len() <= 48 && distinctive {
                    vocab.push(label.to_string());
                    if vocab.len() >= 160 {
                        break;
                    }
                }
            }
        }
        vocab
    }

    fn start_voice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.voice_notice = None;
        if !self.voice_available(cx) {
            return;
        }
        self.activate_pending_draft(window, cx);
        let (Some(helper), Some(thread)) = (self.voice_helper.clone(), self.current_thread().map(|t| t.id)) else {
            return;
        };
        let composer = self.composer.clone();
        let (original, selection) = composer.update(cx, |input, cx| {
            let range = input.selected_text_range(false, window, cx).map(|s| s.range).unwrap_or_default();
            let text = input.text();
            (input.value(), text.offset_utf16_to_offset(range.start)..text.offset_utf16_to_offset(range.end))
        });

        let try_handy = !cfg!(test)
            && matches!(
                self.settings.voice_engine,
                crate::settings::VoiceEngine::Auto | crate::settings::VoiceEngine::Handy
            );
        let handy_started = if try_handy
            && crate::voice::handy::is_available()
            && let Some(handy_bin) = crate::voice::handy::find_handy_binary()
        {
            VoiceSession::start_handy(&helper, &handy_bin, self.settings.voice_handy_model.clone()).ok()
        } else {
            None
        };

        let (using_handy, session, mut rx) = match handy_started {
            Some((session, rx)) => (true, session, rx),
            None => match VoiceSession::start(&helper, &[]) {
                Ok((session, rx)) => (false, session, rx),
                Err(_) => return self.show_voice_notice(VoiceNotice::Failed, thread, cx),
            },
        };
        let vocab = self.voice_project_vocab();
        self.voice_sessions += 1;
        let generation = self.voice_sessions;
        let cap = self.voice_cap;
        let cap = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(cap).await;
            let _ = this.update(cx, |s, cx| s.finish_voice(cx));
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(event) = rx.try_recv() {
                    batch.push(event);
                }
                if this
                    .update_in(cx, |s, window, cx| s.voice_events(generation, batch, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        self.voice = Some(VoiceState {
            thread,
            dictation: Dictation::begin_with_vocab(&original, selection, vocab),
            composer,
            original,
            session,
            phase: VoicePhase::Preparing,
            preparing_progress: None,
            using_handy,
            listened: false,
            started: Instant::now(),
            levels: VecDeque::with_capacity(LEVELS),
            generation,
            painted: Instant::now(),
            _cap: cap,
        });
        cx.notify();
    }

    /// Ask the helper for its last words; they are written when it is done,
    /// or after `DONE_WAIT`, when it is killed.
    pub(crate) fn finish_voice(&mut self, cx: &mut Context<Self>) {
        let Some(voice) = self.voice.as_mut().filter(|v| v.phase != VoicePhase::Finishing) else {
            return;
        };
        let wait = if voice.using_handy { HANDY_DONE_WAIT } else { DONE_WAIT };
        let play_stop = voice.listened;
        voice.phase = VoicePhase::Finishing;
        voice.session.stop();
        voice.session.kill_after(wait);
        if play_stop && let Some(wav) = self.settings.voice_sound.stop_wav() {
            crate::notify::play_wav(wav);
        }
        cx.notify();
    }

    /// Stop at once and write nothing.
    pub(crate) fn cancel_voice(&mut self, cx: &mut Context<Self>) {
        if let Some(mut voice) = self.voice.take() {
            voice.session.cancel();
            cx.notify();
        }
    }

    /// Finish when the shown thread changes away from the recording one.
    pub(super) fn voice_leaves_thread(&mut self, id: Option<usize>, cx: &mut Context<Self>) {
        if self.voice.as_ref().is_some_and(|v| Some(v.thread) != id) {
            self.finish_voice(cx);
        }
    }

    /// An edit takes a denied notice away.
    pub(super) fn voice_edited(&mut self, cx: &mut Context<Self>) {
        if matches!(self.voice_notice, Some((VoiceNotice::MicDenied | VoiceNotice::SpeechDenied, _, _))) {
            self.voice_notice = None;
            cx.notify();
        }
    }

    fn voice_events(&mut self, generation: u64, events: Vec<VoiceEvent>, window: &mut Window, cx: &mut Context<Self>) {
        let start_wav = self.settings.voice_sound.start_wav();
        let Some(voice) = self.voice.as_mut().filter(|v| v.generation == generation) else {
            return;
        };
        let levels_only = events.iter().all(|e| matches!(e, VoiceEvent::Level(_)));
        for event in events {
            let end = match &event {
                VoiceEvent::Ready => {
                    if voice.phase == VoicePhase::Preparing {
                        voice.phase = VoicePhase::Listening;
                        voice.preparing_progress = None;
                        voice.listened = true;
                        if let Some(wav) = start_wav {
                            crate::notify::play_wav(wav);
                        }
                    }
                    continue;
                }
                VoiceEvent::Preparing(progress) => {
                    voice.preparing_progress = *progress;
                    continue;
                }
                VoiceEvent::Level(level) => {
                    if voice.levels.len() == LEVELS {
                        voice.levels.pop_front();
                    }
                    voice.levels.push_back(*level);
                    continue;
                }
                VoiceEvent::Volatile(_) | VoiceEvent::Final(_) | VoiceEvent::Replace { .. } => {
                    voice.dictation.apply(&event);
                    continue;
                }
                VoiceEvent::Done => None,
                // A helper killed after a stop is a finish; otherwise it failed.
                VoiceEvent::Exited => (voice.phase != VoicePhase::Finishing).then_some(VoiceNotice::Failed),
                VoiceEvent::Error { code, .. } => Some(match code {
                    VoiceError::MicDenied => VoiceNotice::MicDenied,
                    VoiceError::SpeechDenied => VoiceNotice::SpeechDenied,
                    _ => VoiceNotice::Failed,
                }),
            };
            return self.end_voice(end, window, cx);
        }
        if !levels_only || voice.painted.elapsed() >= REPAINT {
            voice.painted = Instant::now();
            cx.notify();
        }
    }

    /// Write what was heard into the composer as one edit, then show `notice`,
    /// or `NothingHeard` when nothing was after listening began.
    fn end_voice(&mut self, notice: Option<VoiceNotice>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(voice) = self.voice.take() else { return };
        let shown = voice.composer == self.composer;
        let thread = voice.thread;
        let listened = voice.listened;
        let original = voice.original;
        let wrote = voice.dictation.finish().map(|(text, range, cursor)| {
            voice.composer.update(cx, |input, cx| {
                if input.value() != original {
                    // Edited meanwhile: the saved range no longer fits.
                    input.replace_text_in_range(None, &text, window, cx);
                    return;
                }
                let rope = input.text();
                let range = rope.offset_to_offset_utf16(range.start)..rope.offset_to_offset_utf16(range.end);
                input.replace_text_in_range(Some(range), &text, window, cx);
                // Only the shown composer: moving the cursor focuses the input.
                if shown {
                    input.set_cursor_position(input.text().offset_to_position(cursor), window, cx);
                }
            })
        });
        if let Some(notice) = notice.or((listened && wrote.is_none()).then_some(VoiceNotice::NothingHeard)) {
            self.show_voice_notice(notice, thread, cx);
        }
        cx.notify();
    }

    fn show_voice_notice(&mut self, notice: VoiceNotice, thread: usize, cx: &mut Context<Self>) {
        let at = Instant::now();
        self.voice_notice = Some((notice, thread, at));
        cx.notify();
        if matches!(notice, VoiceNotice::NothingHeard | VoiceNotice::Failed) {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(NOTICE_FOR).await;
                let _ = this.update(cx, |s, cx| {
                    if s.voice_notice.is_some_and(|(_, _, shown)| shown == at) {
                        s.voice_notice = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }
}
