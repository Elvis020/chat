//! What dictation looks like in the composer: the mic, the recording row that
//! takes the chips' place, the live words that take the input's place, and the
//! notice line.
use super::ui::*;
use super::voice::{VoiceNotice, VoicePhase, VoiceState};
use super::*;
use crate::{icons::Glyph, voice::dictation::Dictation};
use gpui_component::{IconName, tooltip::Tooltip};
use std::ops::Range;

const MIC_SETTINGS: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";
const SPEECH_SETTINGS: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_SpeechRecognition";
/// One bar per level reading kept, newest on the right.
const BARS: usize = 48;
/// The composer input's line height in rems (gpui-component's `Input`), and
/// the lines it grows between (`auto_grow(2, 12)`).
const LINE: f32 = 1.25;
const MIN_LINES: f32 = 2.;
const MAX_LINES: f32 = 12.;

/// The live element's text, and the range of it still settling.
pub(super) fn live_text(dictation: &Dictation) -> (String, Range<usize>) {
    let view = dictation.view();
    let start = view.before.len() + view.settled.len();
    let text = [view.before, view.settled, view.volatile, view.after].concat();
    (text, start..start + view.volatile.len())
}

/// `m:ss`.
fn clock(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

impl Workspace {
    /// The recording, when it belongs to `thread`.
    pub(super) fn voice_on(&self, thread: usize) -> Option<&VoiceState> {
        self.voice.as_ref().filter(|v| v.thread == thread)
    }

    /// The mic, once the probe has said the helper can run.
    pub(super) fn voice_mic(&self, colors: Palette, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let ready = matches!(&self.voice_probe, Some((probed, Some(true))) if *probed == self.voice_helper);
        ready.then(|| {
            row()
                .id("voice-mic")
                .debug_selector(|| "voice-mic".into())
                .size(px(26.))
                .flex_shrink_0()
                .justify_center()
                .rounded(px(colors.corner(7.)))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                .active(|s| s.pt(px(1.)).opacity(0.85))
                .child(icon(Glyph::Mic).size(px(15.)))
                .tooltip(|w, cx| Tooltip::new("Speak your prompt · ⌃Space").build(w, cx))
                .on_click(cx.listener(|s, _, window, cx| s.toggle_voice(&ToggleVoice, window, cx)))
        })
    }

    /// In place of the chips: cancel, the pulsing accent dot and its label, the
    /// waveform, the timer and the tick.
    pub(super) fn voice_row(&self, voice: &VoiceState, colors: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let still = crate::motion::reduced();
        let dot = div().size(px(7.)).flex_shrink_0().rounded_full().bg(rgb(colors.blue));
        let dot = if still {
            dot.into_any_element()
        } else {
            dot.with_animation(
                "voice-dot",
                Animation::new(Duration::from_millis(1600)).repeat().with_easing(pulsating_between(0.35, 1.)),
                |d, t| d.opacity(t),
            )
            .into_any_element()
        };
        let label = match voice.phase {
            VoicePhase::Preparing => "Getting speech ready…",
            VoicePhase::Listening | VoicePhase::Finishing => "Listening",
        };
        // Bars not yet heard, and every bar under Reduce Motion, rest as a still track.
        let unheard = BARS.saturating_sub(voice.levels.len());
        let bars = std::iter::repeat_n(None, unheard).chain(voice.levels.iter().map(|l| (!still).then_some(*l)));
        let wave = row()
            .w(px(BARS as f32 * 4. - 2.))
            .min_w_0()
            .h(px(18.))
            .gap(px(2.))
            .justify_end()
            .overflow_hidden()
            .children(bars.map(|level| {
                let bar_color = match level {
                    Some(v) if v > 0.35 => colors.blue,
                    Some(_) => colors.text,
                    None => colors.row_border,
                };
                div()
                    .w(px(2.))
                    .flex_shrink_0()
                    .h(px(2. + 14. * level.unwrap_or(0.).clamp(0., 1.)))
                    .rounded(px(1.))
                    .bg(rgb(bar_color))
            }));
        row()
            .id("voice-row")
            .debug_selector(|| "voice-row".into())
            .h(px(42.))
            .px(px(14.))
            .pb(px(8.))
            .gap(px(6.))
            .items_center()
            .child(
                row()
                    .id("voice-cancel")
                    .size(px(28.))
                    .flex_shrink_0()
                    .justify_center()
                    .rounded_full()
                    .text_color(rgb(colors.muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .active(|s| s.pt(px(1.)).opacity(0.85))
                    .child(icon(IconName::Close).size(px(13.)))
                    .tooltip(|w, cx| Tooltip::new("Cancel · esc").build(w, cx))
                    .on_click(cx.listener(|s, _, _, cx| s.cancel_voice(cx))),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap(px(7.))
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.muted))
                    .child(dot)
                    .child(label),
            )
            .child(wave)
            .child(div().flex_1())
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(mono())
                    .text_size(px(crate::theme::scaled_mono(11.5)))
                    .text_color(rgb(colors.muted))
                    .child(clock(voice.started.elapsed())),
            )
            .child(
                row()
                    .id("voice-done")
                    .size(px(28.))
                    .flex_shrink_0()
                    .justify_center()
                    .rounded_full()
                    .bg(Hsla::from(rgb(colors.text)).opacity(if colors.dark { 0.92 } else { 0.94 }))
                    .text_color(rgb(colors.background))
                    .cursor_pointer()
                    .active(|s| s.pt(px(1.)).opacity(0.85))
                    .child(icon(IconName::Check).size(px(14.)))
                    .tooltip(|w, cx| Tooltip::new("Insert dictation · ↵").build(w, cx))
                    .on_click(cx.listener(|s, _, window, cx| s.toggle_voice(&ToggleVoice, window, cx))),
            )
    }

    /// In place of the input: its text with the words so far, the unsettled
    /// ones quiet, at the input's size and growing as it does. It holds the
    /// input's focus under its own key context, where only Return, Escape and
    /// ⌃Space are bound, so no key edits the hidden text; with no text input
    /// handler, typing does nothing.
    pub(super) fn voice_live(&self, voice: &VoiceState, colors: Palette, cx: &App) -> Stateful<Div> {
        let (text, settling) = live_text(&voice.dictation);
        let quiet = HighlightStyle { color: Some(rgb(colors.quiet).into()), ..Default::default() };
        let words = StyledText::new(text).with_highlights((!settling.is_empty()).then_some((settling, quiet)));
        div()
            .id("voice-live")
            .debug_selector(|| "voice-live".into())
            .key_context("Dictation")
            .track_focus(&self.composer.read(cx).focus_handle(cx))
            .min_h(rems(LINE * MIN_LINES))
            .child(
                // Past 12 lines, the end stays in view.
                col()
                    .max_h(rems(LINE * MAX_LINES))
                    .justify_end()
                    .overflow_hidden()
                    .child(div().flex_shrink_0().w_full().text_sm().line_height(rems(LINE)).text_color(rgb(colors.text)).child(words)),
            )
    }

    /// One line above the field for `thread`'s notice, if it has one.
    pub(super) fn voice_notice_line(&self, thread: usize, colors: Palette) -> Option<Stateful<Div>> {
        let (notice, _, _) = self.voice_notice.filter(|(_, on, _)| *on == thread)?;
        let (copy, settings) = match notice {
            VoiceNotice::NothingHeard => ("Didn't catch anything. Try again a little closer.", None),
            VoiceNotice::MicDenied => ("Chat can't use the microphone.", Some(MIC_SETTINGS)),
            VoiceNotice::SpeechDenied => ("Chat can't use speech recognition.", Some(SPEECH_SETTINGS)),
            VoiceNotice::Failed => ("Speech recognition isn't available right now.", None),
        };
        let ink = if notice == VoiceNotice::NothingHeard { colors.muted } else { colors.text };
        Some(
            row()
                .id("voice-notice")
                .debug_selector(|| "voice-notice".into())
                .px(px(16.))
                .pt(px(10.))
                .gap(px(8.))
                .text_size(px(crate::theme::scaled_ui(12.)))
                .text_color(rgb(ink))
                .child(div().flex_1().min_w_0().truncate().child(copy))
                .children(settings.map(|url| {
                    row()
                        .id("voice-open-settings")
                        .debug_selector(|| "voice-open-settings".into())
                        .flex_shrink_0()
                        .h(px(22.))
                        .px(px(8.))
                        .rounded(px(colors.corner(6.)))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .text_size(px(crate::theme::scaled_ui(11.5)))
                        .text_color(rgb(colors.text))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .active(|s| s.pt(px(1.)).opacity(0.85))
                        .child("Open Settings")
                        .on_click(move |_, _, cx| cx.open_url(url))
                })),
        )
    }
}
