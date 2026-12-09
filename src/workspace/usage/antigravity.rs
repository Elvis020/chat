//! Adapt Gemini quota buckets to the shared charts and display partial readings.

use super::super::{
    Workspace,
    ui::{col, compact_icon_button, row},
};
use super::AntigravityUsage;
use crate::{
    agent::{
        LimitStatus, RateLimit,
        antigravity_usage::{Bucket, Group},
    },
    icons::Glyph,
    theme::Palette,
};
use chrono::{DateTime, Local, Utc};
use gpui::{
    Animation, AnimationExt, Context, Div, FontWeight, InteractiveElement, IntoElement,
    ParentElement, StatefulInteractiveElement, Styled, Transformation, div, prelude::FluentBuilder,
    px, radians, rgb,
};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Neutral,
    Red,
    Amber,
    Green,
}

fn tone(remaining: f64, disabled: bool) -> Tone {
    if disabled {
        Tone::Neutral
    } else if remaining < 0.20 {
        Tone::Red
    } else if remaining < 0.75 {
        Tone::Amber
    } else {
        Tone::Green
    }
}

pub(super) fn tone_color(tone: Tone, colors: Palette) -> u32 {
    match (tone, colors.dark) {
        (Tone::Neutral, _) => colors.muted,
        (Tone::Red, true) => 0xd68e8d,
        (Tone::Amber, true) => 0xc7b783,
        (Tone::Green, true) => 0x8cb797,
        (Tone::Red, false) => colors.red,
        (Tone::Amber, false) => colors.amber,
        (Tone::Green, false) => colors.green,
    }
}

/// A terse relative reset label; an elapsed reset deliberately has no invented
/// next window.
fn countdown(reset: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<String> {
    let reset = reset?;
    let seconds = reset.signed_duration_since(now).num_seconds();
    if seconds <= 0 {
        return Some("Expired".into());
    }

    let minutes = seconds / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    Some(if days > 0 {
        format!("Resets in {days}d {}h", hours % 24)
    } else if hours > 0 {
        format!("Resets in {hours}h {}m", minutes % 60)
    } else if minutes > 0 {
        format!("Resets in {minutes}m")
    } else {
        "Resets in <1m".to_owned()
    })
}

fn reset_tooltip(reset: Option<DateTime<Utc>>) -> Option<String> {
    reset.map(|time| {
        time.with_timezone(&Local)
            .format("%a, %b %-d at %-I:%M %p %Z")
            .to_string()
    })
}

pub(super) fn used_percent(used: f64) -> String {
    if used > 0. && used < 1. {
        "<1%".into()
    } else if used > 99. && used < 100. {
        ">99%".into()
    } else {
        format!("{used:.0}%")
    }
}

fn percent_text(remaining: Option<f64>) -> String {
    let Some(remaining) = remaining else {
        return "—".to_string();
    };
    if remaining > 0. && remaining < 0.01 {
        "<1% left".to_string()
    } else {
        format!("{}% left", (remaining * 100.).floor() as u32)
    }
}

fn reset_is_due(reset: Option<DateTime<Utc>>, now: DateTime<Utc>, disabled: bool) -> bool {
    !disabled && reset.is_some_and(|reset| reset <= now)
}

fn percent_tooltip(remaining: Option<f64>, updated: Option<DateTime<Utc>>) -> Option<String> {
    let remaining = remaining?;
    let mut text = format!("{:.2}% remaining", remaining * 100.);
    if let Some(updated) = updated {
        text.push_str(&format!(
            " · Updated {}",
            updated.with_timezone(&Local).format("%b %-d, %-I:%M %p %Z")
        ));
    }
    Some(text)
}

pub(super) fn chart_tooltip(bucket: &Bucket, updated: Option<DateTime<Utc>>) -> Option<String> {
    let percent = percent_tooltip(bucket.remaining_fraction, updated)?;
    let reset = reset_tooltip(bucket.reset_time)?;
    Some(format!("{percent} · Resets {reset}"))
}

pub(super) fn bucket<'a>(group: &'a Group, window: &str) -> Option<&'a Bucket> {
    group
        .buckets
        .iter()
        .find(|bucket| bucket.window.eq_ignore_ascii_case(window))
}

/// The shared charts need both usage and a live reset to place their time markers.
pub(super) fn chart(
    bucket: Option<&Bucket>,
    window: &str,
    now: DateTime<Utc>,
) -> Option<(RateLimit, Tone)> {
    let bucket = bucket?;
    let reset = bucket.reset_time?;
    if bucket.disabled || reset <= now {
        return None;
    }

    let remaining = bucket.remaining_fraction?.clamp(0., 1.);
    let limit = RateLimit {
        window: window.into(),
        used: Some(100. - remaining * 100.),
        resets_at: Some(reset.timestamp()),
        status: LimitStatus::Allowed,
    };

    Some((limit, tone(remaining, false)))
}

pub(super) fn quota_row(
    id: usize,
    label: &'static str,
    bucket: Option<&Bucket>,
    now: DateTime<Utc>,
    updated: Option<DateTime<Utc>>,
    colors: Palette,
) -> Div {
    let disabled = bucket.is_some_and(|bucket| bucket.disabled);
    let remaining = bucket
        .and_then(|bucket| bucket.remaining_fraction)
        .map(|fraction| fraction.clamp(0., 1.));
    let reset = (!disabled)
        .then(|| bucket.and_then(|bucket| bucket.reset_time))
        .flatten();
    let reset_due = reset_is_due(reset, now, disabled);
    let tone = if reset_due {
        Tone::Neutral
    } else {
        remaining.map_or(Tone::Neutral, |fraction| tone(fraction, disabled))
    };
    let percent = if disabled {
        "Disabled".to_string()
    } else if reset_due {
        "Refresh".to_string()
    } else {
        percent_text(remaining)
    };
    let detail = reset_due
        .then(|| "Refresh to update".to_string())
        .or_else(|| countdown(reset, now));
    let reset_tip = reset_tooltip(reset);
    let percent_tip = (!disabled && !reset_due)
        .then(|| percent_tooltip(remaining, updated))
        .flatten();
    let color = tone_color(tone, colors);

    row()
        .debug_selector(|| format!("gemini-quota-detail-{id}"))
        .px(px(super::PAD))
        .py(px(4.))
        .items_start()
        .justify_between()
        .child(
            col()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .text_color(rgb(colors.text))
                        .child(label),
                )
                .when_some(detail, |row, detail| {
                    row.child(
                        div()
                            .id(("antigravity-reset", id))
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .text_color(rgb(if disabled { colors.quiet } else { colors.muted }))
                            .child(detail)
                            .when_some(reset_tip, |detail, tip| {
                                detail.tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(tip.clone())
                                        .build(window, cx)
                                })
                            }),
                    )
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .id(("antigravity-percent", id))
                .min_w(px(30.))
                .text_right()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(crate::theme::scaled_ui(12.)))
                .text_color(rgb(if disabled { colors.quiet } else { color }))
                .child(percent)
                .when_some(percent_tip, |percent, tip| {
                    percent.tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    })
                }),
        )
}

pub(super) fn header(
    snapshot: Option<&AntigravityUsage>,
    colors: Palette,
    cx: &mut Context<Workspace>,
) -> Div {
    let refreshing = snapshot.is_some_and(|usage| usage.manual_refresh);
    let refresh = if refreshing {
        let icon = gpui_component::Icon::new(Glyph::RotateCcw)
            .size(px(13.))
            .text_color(rgb(colors.muted));
        div()
            .id("usage-refresh")
            .debug_selector(|| "usage-refresh".into())
            .size(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .tooltip(|window, cx| {
                gpui_component::tooltip::Tooltip::new("Refreshing Antigravity usage")
                    .build(window, cx)
            })
            .child(if crate::motion::reduced() {
                icon.into_any_element()
            } else {
                icon.with_animation(
                    "usage-refresh-spin",
                    Animation::new(Duration::from_millis(900)).repeat(),
                    |el, delta| el.transform(Transformation::rotate(radians(-delta * std::f32::consts::TAU))),
                )
                .into_any_element()
            })
            .into_any_element()
    } else {
        compact_icon_button(
            colors,
            "usage-refresh",
            Glyph::RotateCcw,
            "Refresh Antigravity usage",
        )
        .debug_selector(|| "usage-refresh".into())
        .on_click(cx.listener(|workspace, _, _, cx| workspace.refresh_antigravity_usage_manually(cx)))
        .into_any_element()
    };
    let error = snapshot.and_then(|usage| usage.error.as_deref());

    col()
        .child(
            row()
                .h(px(34.))
                .px(px(super::PAD))
                .justify_between()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .text_color(rgb(colors.text))
                        .child("Gemini Models"),
                )
                .child(refresh),
        )
        .when_some(error, |content, error| {
            content.child(
                div()
                    .px(px(super::PAD))
                    .pb(px(4.))
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .text_color(rgb(colors.red))
                    .child(error.to_string()),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{Tone, countdown, percent_text, reset_is_due, tone, used_percent};
    use chrono::DateTime;

    #[test]
    fn charts_use_the_reported_window_and_convert_remaining_to_used() {
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        let reset = now + chrono::Duration::hours(2);
        let mut bucket = super::Bucket {
            window: "5h".into(),
            remaining_fraction: Some(0.97),
            reset_time: Some(reset),
            disabled: false,
        };

        let (limit, color) = super::chart(Some(&bucket), "five_hour", now).unwrap();
        assert_eq!(limit.used, Some(3.));
        assert_eq!(limit.resets_at, Some(reset.timestamp()));
        assert_eq!(color, Tone::Green);

        assert!(super::chart(Some(&bucket), "five_hour", reset).is_none());
        bucket.disabled = true;
        assert!(super::chart(Some(&bucket), "five_hour", now).is_none());
        bucket.disabled = false;
        bucket.reset_time = None;
        assert!(super::chart(Some(&bucket), "five_hour", now).is_none());
    }

    #[test]
    fn remaining_thresholds_include_exact_boundaries() {
        assert_eq!(tone(0.0, false), Tone::Red);
        assert_eq!(tone(0.199, false), Tone::Red);
        assert_eq!(tone(0.20, false), Tone::Amber);
        assert_eq!(tone(0.749, false), Tone::Amber);
        assert_eq!(tone(0.75, false), Tone::Green);
        assert_eq!(tone(1.0, false), Tone::Green);
        assert_eq!(tone(1.0, true), Tone::Neutral);
    }

    #[test]
    fn countdown_uses_compact_days_hours_and_minutes() {
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        assert_eq!(
            countdown(Some(now + chrono::Duration::hours(67)), now).as_deref(),
            Some("Resets in 2d 19h")
        );
        assert_eq!(
            countdown(
                Some(now + chrono::Duration::hours(4) + chrono::Duration::minutes(7)),
                now
            )
            .as_deref(),
            Some("Resets in 4h 7m")
        );
        assert_eq!(countdown(Some(now), now).as_deref(), Some("Expired"));
    }

    #[test]
    fn low_fraction_and_expired_reset_do_not_overstate_available_usage() {
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        assert_eq!(used_percent(99.7), ">99%");
        assert_eq!(used_percent(0.3), "<1%");
        assert_eq!(used_percent(100.), "100%");
        assert_eq!(percent_text(Some(0.003)), "<1% left");
        assert_eq!(percent_text(Some(0.0)), "0% left");
        assert!(reset_is_due(
            Some(now - chrono::Duration::seconds(1)),
            now,
            false
        ));
        assert!(!reset_is_due(
            Some(now - chrono::Duration::seconds(1)),
            now,
            true
        ));
    }
}
