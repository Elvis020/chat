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
/// Ambient noise floor below which heard readings rest as a quiet dot.
const NOISE_FLOOR: f32 = 0.08;
/// Bar width and spacing for the full-width canvas waveform track.
const BAR_WIDTH: f32 = 2.0;
const BAR_GAP: f32 = 3.0;
/// The composer input's line height in rems (gpui-component's `Input`), and
/// the lines it grows between (`auto_grow(2, 12)`).
const LINE: f32 = 1.25;
const MIN_LINES: f32 = 2.;
const MAX_LINES: f32 = 12.;

/// Compute `(height_px, opacity, is_accent)` for one slot on the dotted waveform track.
fn voice_bar_metrics(level: Option<f32>, reduced_motion: bool, edge_fade: f32, dark: bool) -> (f32, f32, bool) {
    let Some(raw) = level.filter(|_| !reduced_motion) else {
        return (2.0, if dark { 0.30 } else { 0.35 }, false);
    };
    let clamped = raw.clamp(0.0, 1.0);
    if clamped <= NOISE_FLOOR {
        return (2.0, 0.42 * edge_fade, true);
    }
    let norm = ((clamped - NOISE_FLOOR) / (1.0 - NOISE_FLOOR)).powf(0.85);
    let height = 2.0 + 14.0 * norm;
    let alpha = (0.58 + 0.42 * norm) * edge_fade;
    (height, alpha, true)
}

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
            VoicePhase::Preparing => match voice.preparing_progress {
                Some(p) => format!("Loading speech model · {}%", (p.clamp(0., 1.) * 100.).round() as u32),
                None if voice.using_handy => "Loading Handy…".to_string(),
                None => "Getting speech ready…".to_string(),
            },
            VoicePhase::Listening => "Listening".to_string(),
            VoicePhase::Finishing => "Transcribing…".to_string(),
        };
        // Dynamically fill the entire available width with dots/bars (no inner box).
        let levels: Vec<f32> = voice.levels.iter().copied().collect();
        let accent = Hsla::from(rgb(colors.blue));
        let track = Hsla::from(rgb(colors.quiet));
        let dark = colors.dark;
        let wave = div()
            .flex_1()
            .min_w_0()
            .h(px(22.))
            .mx(px(4.))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let width = f32::from(bounds.size.width);
                        let height = f32::from(bounds.size.height);
                        let stride = BAR_WIDTH + BAR_GAP;
                        let slots = ((width + BAR_GAP) / stride).floor().max(1.0) as usize;
                        let used_w = slots as f32 * stride - BAR_GAP;
                        let start_x = f32::from(bounds.origin.x) + ((width - used_w) * 0.5).max(0.0);
                        let mid_y = f32::from(bounds.origin.y) + height * 0.5;
                        let scrolling = levels.len() > slots;
                        let visible: &[f32] = if scrolling {
                            &levels[levels.len() - slots..]
                        } else {
                            &levels
                        };
                        for idx in 0..slots {
                            let level = visible.get(idx).copied();
                            let edge_fade = if scrolling && idx < 6 {
                                ((idx + 1) as f32 / 7.0).clamp(0.2, 1.0)
                            } else {
                                1.0
                            };
                            let (bar_h, alpha, is_accent) =
                                voice_bar_metrics(level, still, edge_fade, dark);
                            let color = if is_accent {
                                accent.opacity(alpha)
                            } else {
                                track.opacity(alpha)
                            };
                            let x = start_x + idx as f32 * stride;
                            let y = mid_y - bar_h * 0.5;
                            window.paint_quad(
                                fill(
                                    Bounds::new(point(px(x), px(y)), size(px(BAR_WIDTH), px(bar_h))),
                                    color,
                                )
                                .corner_radii(px(BAR_WIDTH * 0.5)),
                            );
                        }
                    },
                )
                .size_full(),
            );
        row()
            .id("voice-row")
            .debug_selector(|| "voice-row".into())
            .h(px(42.))
            .px(px(14.))
            .pb(px(8.))
            .gap(px(8.))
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
                    .hover(|s| s.opacity(0.85))
                    .active(|s| s.pt(px(1.)).opacity(0.8))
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

#[cfg(test)]
mod voice_wave_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn voice_bar_metrics_separates_dots_ambient_and_speech() {
        let (h_unheard, _, accent_unheard) = voice_bar_metrics(None, false, 1.0, true);
        assert_eq!(h_unheard, 2.0);
        assert!(!accent_unheard);

        let (h_floor, _, accent_floor) = voice_bar_metrics(Some(0.05), false, 1.0, true);
        assert_eq!(h_floor, 2.0);
        assert!(accent_floor);

        let (h_mid, a_mid, accent_mid) = voice_bar_metrics(Some(0.5), false, 1.0, true);
        let (h_peak, a_peak, _) = voice_bar_metrics(Some(1.0), false, 1.0, true);
        assert!(accent_mid);
        assert!(h_mid > 2.0 && h_mid < h_peak);
        assert_eq!(h_peak, 16.0);
        assert!(a_peak > a_mid);

        let (h_still, _, accent_still) = voice_bar_metrics(Some(0.9), true, 1.0, true);
        assert_eq!(h_still, 2.0);
        assert!(!accent_still);
    }
}
