//! Live Agent & System Monitor tab in the right sidebar, modeled after the
//! flat hairline aesthetic of Rex Agent Monitor: borderless KPI columns with
//! fine dotted sparklines, dotted+hatched stacked CPU & Memory bars, an
//! Agents/Processes switchable list with 10s deltas, a 60-second stepped chart
//! inspector with live Disk read/write rates, and a timestamped Events feed.

use super::ui::*;
use super::*;
use crate::monitor::{
    AgentGroup, EventKind, GroupKind, MonitorSort, MonitorViewMode, ProcSample,
    format_bytes_compact, format_pct, format_rate_compact, format_uptime, format_watts,
};
#[cfg(not(test))]
use crate::monitor::MonitorSampler;
#[cfg(not(test))]
use std::time::Duration;

fn metric_accent(colors: Palette, sort: MonitorSort) -> u32 {
    if colors.dark {
        match sort {
            MonitorSort::Cpu => 0x4de09d,
            MonitorSort::Memory => 0x8e8cff,
            MonitorSort::Power => 0xf5b84d,
            MonitorSort::Disk => 0xf06c9b,
        }
    } else {
        match sort {
            MonitorSort::Cpu => colors.green,
            MonitorSort::Memory => colors.blue,
            MonitorSort::Power => colors.amber,
            MonitorSort::Disk => colors.red,
        }
    }
}

fn cyan_accent(colors: Palette) -> u32 {
    if colors.dark { 0x56d8d8 } else { colors.blue }
}

fn group_color(colors: Palette, kind: GroupKind, slot: usize) -> u32 {
    if kind == GroupKind::App {
        if colors.dark { 0x4de09d } else { colors.green }
    } else {
        colors.lane(slot)
    }
}

/// 40-tick chopped-lines token progress bar with optional vertical handoff marker.
pub(super) fn chopped_token_bar(
    colors: Palette,
    segs: Vec<(f64, u32)>,
    threshold_frac: Option<f32>,
) -> impl IntoElement {
    let track_color = hsla_alpha(colors.border, if colors.dark { 0.45 } else { 0.65 });
    let marker_color = hsla_alpha(colors.red, 0.85);
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            if w <= 4.0 || h <= 2.0 {
                return;
            }
            let ticks: usize = 40;
            let gap = 2.0_f32;
            let tick_w = ((w - gap * (ticks as f32 - 1.0)) / ticks as f32).max(1.5);
            let mut thresholds: Vec<(f32, u32)> = Vec::new();
            let mut acc = 0.0_f64;
            for &(frac, color) in &segs {
                if frac > 0.0 {
                    acc += frac;
                    thresholds.push((acc.min(1.0) as f32, color));
                }
            }
            for i in 0..ticks {
                let t_pos = (i as f32 + 0.5) / ticks as f32;
                let fill_c = thresholds
                    .iter()
                    .find(|(end, _)| t_pos <= *end)
                    .map(|(_, color)| hsla_alpha(*color, 0.92))
                    .unwrap_or(track_color);
                let x = f32::from(bounds.origin.x) + i as f32 * (tick_w + gap);
                window.paint_quad(
                    fill(Bounds::new(point(px(x), bounds.origin.y), size(px(tick_w), px(h))), fill_c)
                        .corner_radii(px(1.5)),
                );
            }
            if let Some(frac) = threshold_frac {
                let mx = f32::from(bounds.origin.x) + (w * frac).clamp(0.0, w - 1.5);
                window.paint_quad(fill(
                    Bounds::new(point(px(mx), bounds.origin.y - px(2.)), size(px(1.5), px(h + 4.))),
                    marker_color,
                ));
            }
        },
    )
    .w_full()
    .h(px(12.))
}

fn hsla_alpha(hex: u32, alpha: f32) -> Hsla {
    let mut c: Hsla = rgb(hex).into();
    c.a = alpha.clamp(0.0, 1.0);
    c
}

/// Fine Braille-style dotted sparkline drawn via GPUI canvas quads.
fn dotted_sparkline(
    values: Vec<f64>,
    color: u32,
    zoom_to_range: bool,
    height_px: f32,
    max_pts: usize,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            if bounds.size.width <= px(2.) || bounds.size.height <= px(2.) {
                return;
            }
            let slice = if values.len() > max_pts {
                &values[values.len() - max_pts..]
            } else {
                &values[..]
            };
            let (lo, hi) = if slice.is_empty() {
                (0.0, 1.0)
            } else if zoom_to_range {
                let mut min_v = f64::INFINITY;
                let mut max_v = f64::NEG_INFINITY;
                for &v in slice {
                    min_v = min_v.min(v);
                    max_v = max_v.max(v);
                }
                let span = (max_v - min_v).max(0.02);
                (min_v - span * 0.2, max_v + span * 0.15)
            } else {
                let max_v = slice.iter().copied().fold(0.0_f64, f64::max).max(1.0);
                (0.0, max_v)
            };
            let denom = (hi - lo).max(1e-6);

            let dot = 2.0_f32;
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let slots = max_pts.max(2);
            let step = (w - dot) / (slots - 1) as f32;
            let pad = slots.saturating_sub(slice.len());

            for i in 0..slots {
                let x = f32::from(bounds.origin.x) + i as f32 * step;
                let (norm, active) = if i < pad {
                    (0.0_f32, false)
                } else {
                    let v = slice[i - pad];
                    (((v - lo) / denom).clamp(0.0, 1.0) as f32, true)
                };
                let y = f32::from(bounds.origin.y) + (h - dot) * (1.0 - norm);
                let c = if active {
                    hsla_alpha(color, 0.55 + 0.45 * norm)
                } else {
                    hsla_alpha(color, 0.22)
                };
                window.paint_quad(
                    fill(Bounds::new(point(px(x), px(y)), size(px(dot), px(dot))), c)
                        .corner_radii(px(0.5)),
                );
            }
        },
    )
    .w_full()
    .h(px(height_px))
}

/// Rex-style stacked horizontal bar with colored agent segments, slate rest/cached,
/// two-row fine dotted track for free capacity, and red diagonal hatching past the
/// high-water threshold.
fn rex_stacked_bar(
    segments: Vec<(f32, u32)>,
    high_mark: f32,
    dot_color: u32,
    danger_color: u32,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            if w <= 4.0 || h <= 4.0 {
                return;
            }

            // 1. Two-row fine dotted track across the non-danger area.
            let danger_x = ox + w * high_mark;
            let dot_c = hsla_alpha(dot_color, 0.42);
            let mut dx = ox + 2.0;
            while dx < danger_x - 2.0 {
                window.paint_quad(fill(
                    Bounds::new(point(px(dx), px(oy + h * 0.28)), size(px(1.5), px(1.5))),
                    dot_c,
                ));
                window.paint_quad(fill(
                    Bounds::new(point(px(dx), px(oy + h * 0.68)), size(px(1.5), px(1.5))),
                    dot_c,
                ));
                dx += 5.5;
            }

            // 2. Subtle red diagonal hatching past the high-water mark.
            let hatch_c = hsla_alpha(danger_color, 0.35);
            let mut hx = danger_x;
            while hx < ox + w - 1.0 {
                let steps = 5;
                for s in 0..steps {
                    let frac = s as f32 / (steps - 1) as f32;
                    let sx = hx + (1.0 - frac) * 4.0;
                    let sy = oy + 1.0 + frac * (h - 3.0);
                    if sx >= danger_x && sx <= ox + w - 1.5 {
                        window.paint_quad(fill(
                            Bounds::new(point(px(sx), px(sy)), size(px(1.2), px(2.0))),
                            hatch_c,
                        ));
                    }
                }
                hx += 5.5;
            }

            // 3. Filled segments from left to right.
            let mut cursor = 0.0_f32;
            for (frac, color) in &segments {
                let f = frac.clamp(0.0, (1.0 - cursor).max(0.0));
                if f <= 0.001 {
                    continue;
                }
                let sw = (w * f).max(2.0).min(w - w * cursor);
                if sw <= 0.5 {
                    continue;
                }
                window.paint_quad(fill(
                    Bounds::new(point(px(ox + w * cursor), px(oy)), size(px(sw), px(h))),
                    rgb(*color),
                ));
                cursor += f;
                if cursor >= 1.0 {
                    break;
                }
            }
        },
    )
    .w_full()
    .h(px(14.))
}

/// 60-second stepped bar chart matching Images 6 & 7: subtle left/bottom axes,
/// optional 100% dashed red threshold line, and multi-tone vertical bars with a
/// brighter highlight cap on peaks.
fn rex_detail_chart(
    values: Vec<f64>,
    sort: MonitorSort,
    dark: bool,
    axis_color: u32,
    danger_color: u32,
    height_px: f32,
) -> impl IntoElement {
    let (base_hex, mid_hex, peak_hex) = match sort {
        MonitorSort::Cpu => {
            if dark {
                (0x289e68, 0x4de09d, 0xf2a65a)
            } else {
                (0x1f8a5b, 0x34b87c, 0xd97706)
            }
        }
        MonitorSort::Memory => {
            if dark {
                (0x5252b8, 0x8e8cff, 0xc4c3ff)
            } else {
                (0x3b5bdb, 0x5c7cfa, 0x91a7ff)
            }
        }
        MonitorSort::Power => {
            if dark {
                (0xb87a24, 0xf5b84d, 0xffe099)
            } else {
                (0xb45309, 0xd97706, 0xf59e0b)
            }
        }
        MonitorSort::Disk => {
            if dark {
                (0xb84072, 0xf06c9b, 0xffb3cd)
            } else {
                (0xbe185d, 0xec4899, 0xf472b6)
            }
        }
    };

    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            if w <= 8.0 || h <= 8.0 {
                return;
            }

            let axis_c = hsla_alpha(axis_color, 0.35);
            // Left and bottom 1px hairline axes.
            window.paint_quad(fill(
                Bounds::new(point(px(ox), px(oy)), size(px(1.0), px(h))),
                axis_c,
            ));
            window.paint_quad(fill(
                Bounds::new(point(px(ox), px(oy + h - 1.0)), size(px(w), px(1.0))),
                axis_c,
            ));

            let max_bars = 48usize;
            let slice = if values.len() > max_bars {
                &values[values.len() - max_bars..]
            } else {
                &values[..]
            };
            let raw_max = slice.iter().copied().fold(0.0_f64, f64::max);
            let scale_max = if sort == MonitorSort::Cpu {
                raw_max.max(10.0)
            } else {
                raw_max.max(1.0)
            };

            // Optional red dotted 100% line when CPU exceeds 100%.
            if sort == MonitorSort::Cpu && scale_max > 105.0 {
                let y100 = oy + (h - 2.0) * (1.0 - (100.0 / scale_max) as f32);
                let line_c = hsla_alpha(danger_color, 0.45);
                let mut lx = ox + 3.0;
                while lx < ox + w - 2.0 {
                    window.paint_quad(fill(
                        Bounds::new(point(px(lx), px(y100)), size(px(2.0), px(1.0))),
                        line_c,
                    ));
                    lx += 4.5;
                }
            }

            let chart_x = ox + 3.0;
            let chart_w = (w - 4.0).max(4.0);
            let chart_h = (h - 3.0).max(4.0);
            let bar_w = chart_w / max_bars as f32;
            let pad = max_bars.saturating_sub(slice.len());

            for (idx, &v) in slice.iter().enumerate() {
                if v <= 0.001 {
                    continue;
                }
                let norm = (v / scale_max).clamp(0.0, 1.0) as f32;
                let bh = (norm * chart_h).max(2.0);
                let bx = chart_x + (pad + idx) as f32 * bar_w;
                let by = oy + chart_h - bh + 1.0;
                let bw = (bar_w - 0.5).max(1.5);

                // Base body
                window.paint_quad(fill(
                    Bounds::new(point(px(bx), px(by)), size(px(bw), px(bh))),
                    rgb(base_hex),
                ));
                // Upper brighter band
                if bh > 5.0 {
                    let mid_h = (bh * 0.42).max(2.0);
                    window.paint_quad(fill(
                        Bounds::new(point(px(bx), px(by)), size(px(bw), px(mid_h))),
                        rgb(mid_hex),
                    ));
                }
                // Peak highlight cap on spikes
                if norm >= 0.72 && bh > 8.0 {
                    let cap_h = (bh * 0.22).clamp(2.0, 6.0);
                    window.paint_quad(fill(
                        Bounds::new(point(px(bx), px(by)), size(px(bw), px(cap_h))),
                        rgb(peak_hex),
                    ));
                }
            }
        },
    )
    .w_full()
    .h(px(height_px))
}

impl Workspace {
    /// Starts the background telemetry sampler loop on GPUI's background executor.
    #[cfg(not(test))]
    pub(super) fn start_monitor_loop(&mut self, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            let mut sampler = MonitorSampler::new();
            loop {
                let (dev_pids, sleep_ms) = match this.update(cx, |s, _| {
                    let pids = s.dev_servers.running_pids();
                    let delay = if !s.window_active {
                        4000
                    } else if s.side_open && s.side == Side::Monitor {
                        1000
                    } else {
                        3000
                    };
                    (pids, delay)
                }) {
                    Ok(v) => v,
                    Err(_) => break,
                };

                let (next_sampler, snap) = cx
                    .background_executor()
                    .spawn(async move {
                        let snap = sampler.sample(&dev_pids);
                        (sampler, snap)
                    })
                    .await;
                sampler = next_sampler;

                let updated = this.update(cx, |s, cx| {
                    let still_exists = s.monitor_selected.is_some_and(|pid| {
                        snap.groups
                            .iter()
                            .any(|g| g.root_pid == pid || g.children.iter().any(|c| c.pid == pid))
                    });
                    if !still_exists {
                        s.monitor_selected = snap
                            .groups
                            .iter()
                            .max_by(|a, b| {
                                a.cpu_pct
                                    .total_cmp(&b.cpu_pct)
                                    .then_with(|| a.mem_bytes.cmp(&b.mem_bytes))
                            })
                            .map(|g| g.root_pid);
                    }
                    s.monitor = snap;
                    if s.window_active && s.side_open && s.side == Side::Monitor {
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }

                cx.background_executor()
                    .timer(Duration::from_millis(sleep_ms))
                    .await;
            }
        });
        self._monitor_task = Some(task);
    }

    pub(super) fn monitor_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = *cx.global::<Palette>();
        let snap = &self.monitor;
        let cyan = cyan_accent(colors);

        // Single-section header: AGENTS / N agents
        let header = row()
            .w_full()
            .pb(px(7.))
            .items_center()
            .justify_between()
            .gap(px(6.))
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .child(
                row()
                    .items_baseline()
                    .gap(px(5.))
                    .min_w_0()
                    .child(
                        div()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(10.5)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(colors.text))
                            .child("AGENTS"),
                    )
                    .child(
                        div()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(10.)))
                            .text_color(rgb(colors.quiet))
                            .child("/"),
                    )
                    .child(
                        div()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(10.)))
                            .text_color(rgb(cyan))
                            .truncate()
                            .child(format!("{} agents", snap.total_agents)),
                    ),
            );

        self.monitor_traces_page(colors, header, cx)
    }

    fn monitor_traces_page(&self, colors: Palette, header: Div, cx: &mut Context<Self>) -> Div {
        let cyan = cyan_accent(colors);
        let now_ms = crate::model::now_ms();
        let (traces, _alerts) = collect_agent_traces(&self.projects, now_ms);
        let active_tid = self.current_thread().map(|t| t.id as u64);

        let selected_key = self
            .monitor_trace_selected
            .filter(|k| traces.iter().any(|t| (t.thread_id, t.turn_index) == *k))
            .or_else(|| {
                active_tid.and_then(|tid| {
                    traces
                        .iter()
                        .find(|t| t.thread_id == tid)
                        .map(|t| (t.thread_id, t.turn_index))
                })
            })
            .or_else(|| traces.first().map(|t| (t.thread_id, t.turn_index)));

        let waterfall_card = selected_key
            .and_then(|k| traces.iter().find(|t| (t.thread_id, t.turn_index) == k))
            .map(|tr| {
                let mut span_rows = col().gap(px(4.));
                let max_est_tokens = tr
                    .spans
                    .iter()
                    .map(|s| s.est_tokens)
                    .max()
                    .unwrap_or(1)
                    .max(1);

                // Top-level LLM turn span
                span_rows = span_rows.child(waterfall_row(
                    colors,
                    &tr.model,
                    "llm",
                    0.0,
                    1.0,
                    if tr.is_error() { colors.red } else { cyan },
                    format_duration_ms(tr.duration_ms),
                ));

                for sp in &tr.spans {
                    let frac = (sp.est_tokens as f32 / max_est_tokens as f32).clamp(0.06, 1.0);
                    let bar_color = if sp.denied > 0 {
                        colors.red
                    } else if sp.running > 0 {
                        cyan
                    } else if sp.tag == "think" {
                        if colors.dark { 0x8e8cff } else { colors.blue }
                    } else if sp.tag == "out" {
                        if colors.dark { 0x9ca3af } else { colors.muted }
                    } else if sp.est_tokens >= 2_000 {
                        colors.amber
                    } else if colors.dark {
                        0x4de09d
                    } else {
                        colors.green
                    };
                    let tok_label = if sp.est_tokens > 0 {
                        format!("~{}", format_compact_tokens(sp.est_tokens))
                    } else {
                        String::new()
                    };
                    let meta = if sp.denied > 0 {
                        if tok_label.is_empty() {
                            "err".to_string()
                        } else {
                            format!("{tok_label} err")
                        }
                    } else if sp.running > 0 {
                        if tok_label.is_empty() {
                            "live".to_string()
                        } else {
                            format!("{tok_label} ·")
                        }
                    } else if !tok_label.is_empty() {
                        tok_label
                    } else if sp.calls > 1 {
                        format!("{}x", sp.calls)
                    } else {
                        "ok".to_string()
                    };
                    let short_name = compact_span_label(&sp.kind);
                    span_rows = span_rows.child(waterfall_row(
                        colors,
                        &short_name,
                        sp.tag,
                        0.0,
                        frac,
                        bar_color,
                        meta,
                    ));
                }

                let mut thread_turns: Vec<usize> = traces
                    .iter()
                    .filter(|t| t.thread_id == tr.thread_id)
                    .map(|t| t.turn_index)
                    .collect();
                thread_turns.sort_unstable();
                let turn_pos = thread_turns.iter().position(|&idx| idx == tr.turn_index);
                let prev_turn = turn_pos
                    .and_then(|p| p.checked_sub(1))
                    .map(|p| thread_turns[p]);
                let next_turn = turn_pos.and_then(|p| thread_turns.get(p + 1).copied());
                let total_turns = thread_turns.len();
                let tid = tr.thread_id;

                let turn_pill = {
                    let mut pill = row()
                        .items_center()
                        .rounded(px(3.))
                        .border_1()
                        .border_color(rgb(colors.row_border))
                        .overflow_hidden();

                    if total_turns > 1 {
                        let prev_btn = div()
                            .id("trace-turn-prev")
                            .px(px(5.))
                            .py(px(1.))
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(9.5)))
                            .when_some(prev_turn, |d, idx| {
                                d.cursor_pointer()
                                    .text_color(rgb(colors.muted))
                                    .hover(|h| h.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                    .tooltip(move |w, cx| {
                                        gpui_component::tooltip::Tooltip::new(format!(
                                            "Previous turn (#{})",
                                            idx + 1
                                        ))
                                        .build(w, cx)
                                    })
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.monitor_trace_selected = Some((tid, idx));
                                        cx.notify();
                                    }))
                            })
                            .when(prev_turn.is_none(), |d| {
                                d.text_color(rgb(colors.quiet)).opacity(0.4)
                            })
                            .child("‹");

                        let next_btn = div()
                            .id("trace-turn-next")
                            .px(px(5.))
                            .py(px(1.))
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(9.5)))
                            .when_some(next_turn, |d, idx| {
                                d.cursor_pointer()
                                    .text_color(rgb(colors.muted))
                                    .hover(|h| h.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                    .tooltip(move |w, cx| {
                                        gpui_component::tooltip::Tooltip::new(format!(
                                            "Next turn (#{})",
                                            idx + 1
                                        ))
                                        .build(w, cx)
                                    })
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.monitor_trace_selected = Some((tid, idx));
                                        cx.notify();
                                    }))
                            })
                            .when(next_turn.is_none(), |d| {
                                d.text_color(rgb(colors.quiet)).opacity(0.4)
                            })
                            .child("›");

                        pill = pill
                            .child(prev_btn)
                            .child(
                                div()
                                    .px(px(4.))
                                    .py(px(1.))
                                    .border_x_1()
                                    .border_color(rgb(colors.row_border))
                                    .font_family(crate::theme::mono())
                                    .text_size(px(crate::theme::scaled_ui(9.)))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(cyan))
                                    .child(format!("#{}/{}", tr.turn_index + 1, total_turns)),
                            )
                            .child(next_btn);
                    } else {
                        pill = pill.child(
                            div()
                                .px(px(5.))
                                .py(px(1.))
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(9.)))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(cyan))
                                .child(format!("#{}", tr.turn_index + 1)),
                        );
                    }

                    pill
                };

                let copy_payload = format_trace_for_copy(tr);
                let copied = self.trace_copied_at.is_some();
                let open_lessons = crate::trace_learning::open_lesson_count();
                let lessons_label = if open_lessons > 0 {
                    format!("{open_lessons} .md")
                } else {
                    "notes .md".to_string()
                };
                let lessons_trace_metrics = crate::trace_learning::TurnMetrics {
                    thread_title: tr.thread_title.clone(),
                    turn_number: tr.turn_index + 1,
                    model: tr.model.clone(),
                    duration_ms: tr.duration_ms,
                    tokens_total: tr.tokens,
                    tokens_input: tr.token_breakdown.map_or(0, |tb| tb.input),
                    tokens_output: tr.token_breakdown.map_or(0, |tb| tb.output),
                    cache_read: tr.token_breakdown.map_or(0, |tb| tb.cache_read),
                    cost: tr.cost,
                    denied: tr.denied,
                    stop: tr.stop.to_string(),
                    span_count: tr.spans.len(),
                    edit_count: tr
                        .spans
                        .iter()
                        .filter(|sp| sp.tag == "edit")
                        .map(|sp| sp.calls)
                        .sum(),
                    run_count: tr
                        .spans
                        .iter()
                        .filter(|sp| sp.tag == "run")
                        .map(|sp| sp.calls)
                        .sum(),
                    oversized_run_tokens: tr
                        .spans
                        .iter()
                        .filter(|sp| sp.tag == "run")
                        .map(|sp| sp.est_tokens)
                        .max()
                        .unwrap_or(0),
                    oversized_edit_tokens: tr
                        .spans
                        .iter()
                        .filter(|sp| sp.tag == "edit")
                        .map(|sp| sp.est_tokens)
                        .max()
                        .unwrap_or(0),
                    has_scratch_artifact: tr
                        .spans
                        .iter()
                        .any(|sp| sp.kind.contains("/scratch/") || sp.kind.contains("\\scratch\\")),
                    repeated_tag: {
                        let mut counts = std::collections::HashMap::<&str, u32>::new();
                        for sp in &tr.spans {
                            if sp.tag != "think" && sp.tag != "out" {
                                *counts.entry(sp.tag).or_insert(0) += sp.calls;
                            }
                        }
                        counts
                            .into_iter()
                            .filter(|(_, c)| *c >= 4)
                            .max_by_key(|(_, c)| *c)
                            .map(|(t, c)| (t.to_string(), c))
                    },
                };
                col()
                    .w_full()
                    .min_w_0()
                    .flex_1()
                    .min_h_0()
                    .p(px(8.))
                    .gap(px(6.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .bg(rgb(colors.panel))
                    .overflow_hidden()
                    .child(
                        row()
                            .flex_shrink_0()
                            .pb(px(6.))
                            .border_b_1()
                            .border_color(rgb(colors.row_border))
                            .justify_between()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .font_family(crate::theme::mono())
                                            .text_size(px(crate::theme::scaled_ui(9.5)))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(cyan))
                                            .child("SPANS"),
                                    )
                                    .child(turn_pill),
                            )
                            .child(
                                row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .font_family(crate::theme::mono())
                                            .text_size(px(crate::theme::scaled_ui(9.)))
                                            .text_color(rgb(colors.quiet))
                                            .child(format!(
                                                "{} · ${:.3} · {}",
                                                format_compact_tokens(tr.tokens),
                                                tr.cost,
                                                tr.stop
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("trace-lessons-btn")
                                            .px(px(5.))
                                            .h(px(18.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(colors.corner(3.)))
                                            .border_1()
                                            .border_color(hsla_alpha(
                                                if open_lessons > 0 { colors.amber } else { colors.row_border },
                                                if open_lessons > 0 { 0.45 } else { 1.0 },
                                            ))
                                            .bg(hsla_alpha(
                                                if open_lessons > 0 { colors.amber } else { colors.hover },
                                                if open_lessons > 0 { 0.12 } else { 0.35 },
                                            ))
                                            .cursor_pointer()
                                            .font_family(crate::theme::mono())
                                            .text_size(px(crate::theme::scaled_ui(8.5)))
                                            .text_color(rgb(if open_lessons > 0 {
                                                colors.amber
                                            } else {
                                                colors.muted
                                            }))
                                            .hover(|h| h.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                            .tooltip(move |w, cx| {
                                                gpui_component::tooltip::Tooltip::new(
                                                    "Open self-improvements.md (learn from this turn)",
                                                )
                                                .build(w, cx)
                                            })
                                            .on_click(cx.listener(move |s, _, _, cx| {
                                                let path = if open_lessons == 0 {
                                                    crate::trace_learning::record_turn(&lessons_trace_metrics)
                                                        .map(|(p, _)| p)
                                                        .or_else(crate::trace_learning::ensure_markdown_exists)
                                                } else {
                                                    crate::trace_learning::ensure_markdown_exists()
                                                };
                                                if let Some(path) = path {
                                                    s.open_at(path, None, cx);
                                                }
                                            }))
                                            .child(lessons_label),
                                    )
                                    .child(
                                        div()
                                            .id("trace-copy-btn")
                                            .size(px(20.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(colors.corner(4.)))
                                            .cursor_pointer()
                                            .text_color(rgb(if copied {
                                                colors.green
                                            } else {
                                                colors.muted
                                            }))
                                            .hover(|h| {
                                                h.bg(rgb(colors.hover)).text_color(rgb(if copied {
                                                    colors.green
                                                } else {
                                                    colors.text
                                                }))
                                            })
                                            .tooltip(move |w, cx| {
                                                gpui_component::tooltip::Tooltip::new(if copied {
                                                    "Copied trace"
                                                } else {
                                                    "Copy trace"
                                                })
                                                .build(w, cx)
                                            })
                                            .on_click(cx.listener(move |s, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_payload.clone(),
                                                ));
                                                let copied_at = Instant::now();
                                                s.trace_copied_at = Some(copied_at);
                                                cx.notify();
                                                cx.spawn(async move |this, cx| {
                                                    cx.background_executor()
                                                        .timer(Duration::from_millis(1800))
                                                        .await;
                                                    let _ = this.update(cx, |s, cx| {
                                                        if s.trace_copied_at == Some(copied_at) {
                                                            s.trace_copied_at = None;
                                                            cx.notify();
                                                        }
                                                    });
                                                })
                                                .detach();
                                            }))
                                            .child(
                                                icon(if copied {
                                                    gpui_component::IconName::Check
                                                } else {
                                                    gpui_component::IconName::Copy
                                                })
                                                .size(px(12.)),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(
                                div()
                                    .id("span-waterfall-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .overflow_x_hidden()
                                    .track_scroll(&self.side_scroll)
                                    .child(span_rows),
                            )
                            .slim_vertical_scrollbar(&self.side_scroll),
                    )
            });

        let body = waterfall_card.unwrap_or_else(|| {
            col()
                .w_full()
                .min_w_0()
                .flex_1()
                .p(px(12.))
                .rounded(px(4.))
                .border_1()
                .border_color(rgb(colors.row_border))
                .bg(rgb(colors.panel))
                .overflow_hidden()
                .child(
                    div()
                        .font_family(crate::theme::mono())
                        .text_size(px(crate::theme::scaled_ui(10.)))
                        .text_color(rgb(colors.quiet))
                        .child("Click a dot in chat to inspect that turn's spans."),
                )
        });

        col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .px(px(10.))
            .py(px(8.))
            .gap(px(9.))
            .child(header.w_full().min_w_0().flex_shrink_0())
            .child(self.context_combined_top(cx).w_full().min_w_0().flex_shrink_0())
            .child(body)
    }

    fn rex_token_budget_section(&self, colors: Palette, _cx: &mut Context<Self>) -> Div {
        let cyan = cyan_accent(colors);
        let mem_purple = if colors.dark { 0x8e8cff } else { colors.blue };
        let sys_green = if colors.dark { 0x4de09d } else { colors.green };

        let token_cap = self.settings.effective_auto_handoff_tokens();
        let (used, window, handoff_limit, conv_t, tools_t, ovhd_t, sys_t) = self
            .current_thread()
            .map(|thread| {
                let (used, win) = thread.usage.unwrap_or((0, 0));
                let limit = thread.context_handoff_limit(token_cap).map(|(_, _, lim)| lim);
                if let Some(a) = &thread.latest_audit {
                    let u = if a.used_tokens > 0 { a.used_tokens } else { used };
                    let w = if a.window_size > 0 { a.window_size } else { win };
                    let ovhd = a.instructions_tokens + a.skills_tokens + a.frontmatter_tokens;
                    (u, w, limit, a.conversation_tokens, a.tool_output_tokens, ovhd, a.system_tokens)
                } else {
                    (used, win, limit, used, 0, 0, 0)
                }
            })
            .unwrap_or((0, 0, None, 0, 0, 0, 0));

        let pct = if window > 0 {
            (used as f64 / window as f64 * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let fmt_tok = |n: u64| -> String {
            if n >= 1_000_000 {
                format!("{:.1}M", n as f64 / 1_000_000.0)
            } else if n >= 1_000 {
                format!("{:.0}k", n as f64 / 1_000.0)
            } else {
                format!("{n}")
            }
        };

        let summary_text = if window > 0 {
            format!("{} / {} · {:.0}%", fmt_tok(used), fmt_tok(window), pct)
        } else {
            "no context snapshot".to_string()
        };
        let limit_label = handoff_limit
            .filter(|&lim| window > 0 && lim < window)
            .map(|lim| format!("handoff {}", fmt_tok(lim)));

        let seg_sum = conv_t + tools_t + ovhd_t + sys_t;
        let denom = if window > 0 { window.max(seg_sum).max(1) } else { seg_sum.max(1) } as f64;
        let segs: Vec<(f64, u32)> = if seg_sum > 0 {
            vec![
                (conv_t as f64 / denom, colors.blue),
                (tools_t as f64 / denom, colors.amber),
                (ovhd_t as f64 / denom, mem_purple),
                (sys_t as f64 / denom, sys_green),
            ]
        } else {
            Vec::new()
        };
        let threshold_frac = handoff_limit
            .filter(|&lim| window > 0 && lim < window)
            .map(|lim| (lim as f64 / denom).clamp(0.0, 1.0) as f32);
        let track_color = hsla_alpha(colors.border, if colors.dark { 0.45 } else { 0.65 });
        let marker_color = hsla_alpha(colors.red, 0.85);

        let bar = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                if w <= 4.0 || h <= 2.0 {
                    return;
                }
                let ticks: usize = 40;
                let gap = 2.0_f32;
                let tick_w = ((w - gap * (ticks as f32 - 1.0)) / ticks as f32).max(1.5);
                let mut thresholds: Vec<(f32, u32)> = Vec::new();
                let mut acc = 0.0_f64;
                for &(frac, color) in &segs {
                    if frac > 0.0 {
                        acc += frac;
                        thresholds.push((acc.min(1.0) as f32, color));
                    }
                }
                for i in 0..ticks {
                    let t_pos = (i as f32 + 0.5) / ticks as f32;
                    let fill_c = thresholds
                        .iter()
                        .find(|(end, _)| t_pos <= *end)
                        .map(|(_, color)| hsla_alpha(*color, 0.92))
                        .unwrap_or(track_color);
                    let x = f32::from(bounds.origin.x) + i as f32 * (tick_w + gap);
                    window.paint_quad(
                        fill(Bounds::new(point(px(x), bounds.origin.y), size(px(tick_w), px(h))), fill_c)
                            .corner_radii(px(1.5)),
                    );
                }
                if let Some(frac) = threshold_frac {
                    let mx = f32::from(bounds.origin.x) + (w * frac).clamp(0.0, w - 1.5);
                    window.paint_quad(fill(
                        Bounds::new(point(px(mx), bounds.origin.y - px(2.)), size(px(1.5), px(h + 4.))),
                        marker_color,
                    ));
                }
            },
        )
        .w_full()
        .h(px(12.));

        let mut legend = row().w_full().flex_wrap().gap(px(8.)).items_center();
        for (label, value, color) in [
            ("conv", conv_t, colors.blue),
            ("tools", tools_t, colors.amber),
            ("inst+skills", ovhd_t, mem_purple),
            ("sys", sys_t, sys_green),
        ] {
            if value > 0 {
                legend = legend.child(
                    row()
                        .gap(px(3.))
                        .items_center()
                        .font_family(crate::theme::mono())
                        .text_size(px(crate::theme::scaled_ui(8.5)))
                        .child(div().size(px(5.)).rounded(px(1.)).bg(rgb(color)))
                        .child(div().text_color(rgb(colors.quiet)).child(label))
                        .child(div().text_color(rgb(colors.muted)).child(fmt_tok(value))),
                );
            }
        }

        col()
            .w_full()
            .p(px(7.))
            .gap(px(5.))
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(colors.row_border))
            .child(
                row()
                    .w_full()
                    .items_baseline()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        row()
                            .gap(px(6.))
                            .items_baseline()
                            .child(
                                div()
                                    .font_family(crate::theme::mono())
                                    .text_size(px(crate::theme::scaled_ui(9.)))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(cyan))
                                    .child("TOKENS USED"),
                            )
                            .child(
                                div()
                                    .font_family(crate::theme::mono())
                                    .text_size(px(crate::theme::scaled_ui(9.5)))
                                    .text_color(rgb(colors.text))
                                    .child(summary_text),
                            ),
                    )
                    .when_some(limit_label, |r, text| {
                        r.child(
                            div()
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(8.5)))
                                .text_color(rgb(colors.red))
                                .child(text),
                        )
                    }),
            )
            .child(bar)
            .when(seg_sum > 0, |c| c.child(legend))
    }

    #[allow(clippy::too_many_arguments)]
    fn kpi_col(
        &self,
        colors: Palette,
        metric: MonitorSort,
        left_rule: bool,
        label: &'static str,
        num: String,
        unit: String,
        history: &[f64],
        zoom_range: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = self.monitor_sort == metric;
        let accent = metric_accent(colors, metric);
        let cyan = cyan_accent(colors);

        col()
            .id(("monitor-kpi", metric as usize))
            .flex_1()
            .min_w_0()
            .when(left_rule, |s| {
                s.border_l_1()
                    .border_color(rgb(colors.row_border))
                    .pl(px(7.))
            })
            .pr(px(5.))
            .py(px(2.))
            .gap(px(3.))
            .cursor_pointer()
            .rounded(px(3.))
            .hover(|s| s.bg(rgb(colors.hover)))
            .on_click(cx.listener(move |s, _, _, cx| {
                s.monitor_sort = metric;
                cx.notify();
            }))
            .child(
                div()
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(9.)))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(rgb(if active { cyan } else { colors.muted }))
                    .child(label),
            )
            .child(
                row()
                    .items_baseline()
                    .gap(px(2.))
                    .min_w_0()
                    .child(
                        div()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(colors.text))
                            .child(num),
                    )
                    .when(!unit.is_empty(), |r| {
                        r.child(
                            div()
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(9.)))
                                .text_color(rgb(colors.quiet))
                                .truncate()
                                .child(unit),
                        )
                    }),
            )
            .child(dotted_sparkline(
                history.to_vec(),
                accent,
                zoom_range,
                14.0,
                14,
            ))
    }

    fn rex_stacked_bars_section(
        &self,
        colors: Palette,
        snap: &crate::monitor::MonitorSnapshot,
    ) -> Div {
        let cyan = cyan_accent(colors);
        let rest_color = if colors.dark { 0x525263 } else { 0x9ca3af };
        let cached_color = if colors.dark { 0x333340 } else { 0xd1d5db };

        // --- CPU · BY AGENT ---
        let cores_f = snap.cpu_cores.max(1) as f64;
        let rest_cpu = (snap.system_cpu_pct - snap.agents_cpu_machine_pct).max(0.0);
        let mut cpu_segs: Vec<(f32, u32)> = snap
            .groups
            .iter()
            .filter_map(|g| {
                let frac = (g.cpu_pct / cores_f / 100.0) as f32;
                (frac >= 0.002).then_some((frac, group_color(colors, g.kind, g.color_slot)))
            })
            .collect();
        if rest_cpu >= 0.2 {
            cpu_segs.push(((rest_cpu / 100.0) as f32, rest_color));
        }

        let cpu_block = col()
            .w_full()
            .gap(px(3.))
            .child(
                row()
                    .w_full()
                    .items_baseline()
                    .justify_between()
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(9.5)))
                    .child(div().text_color(rgb(colors.muted)).child("CPU · BY AGENT"))
                    .child(
                        row()
                            .gap(px(4.))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(colors.text))
                                    .child(format_pct(snap.system_cpu_pct)),
                            )
                            .child(
                                div()
                                    .text_color(rgb(cyan))
                                    .child(format!("of {} cores", snap.cpu_cores)),
                            ),
                    ),
            )
            .child(rex_stacked_bar(cpu_segs, 0.85, colors.quiet, colors.red))
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(9.)))
                    .text_color(rgb(colors.quiet))
                    .child(
                        row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                row()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(div().size(px(6.)).bg(rgb(metric_accent(colors, MonitorSort::Cpu))))
                                    .child(format!("agents {}", format_pct(snap.agents_cpu_machine_pct))),
                            )
                            .child(
                                row()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(div().size(px(6.)).bg(rgb(rest_color)))
                                    .child(format!("rest {}", format_pct(rest_cpu))),
                            ),
                    )
                    .child("high 85% ▲"),
            );

        // --- MEMORY · BY AGENT ---
        let mem_total = snap.mem_total_bytes.max(1) as f64;
        let mem_rest = snap.mem_used_bytes.saturating_sub(snap.mem_agents_bytes);
        let mut mem_segs: Vec<(f32, u32)> = snap
            .groups
            .iter()
            .filter_map(|g| {
                let frac = (g.mem_bytes as f64 / mem_total) as f32;
                (frac >= 0.003).then_some((frac, group_color(colors, g.kind, g.color_slot)))
            })
            .collect();
        let rest_frac = (mem_rest as f64 / mem_total) as f32;
        if rest_frac >= 0.003 {
            mem_segs.push((rest_frac, rest_color));
        }
        let cached_frac = (snap.mem_cached_bytes as f64 / mem_total) as f32;
        if cached_frac >= 0.003 {
            mem_segs.push((cached_frac.min(0.35), cached_color));
        }

        let mem_block = col()
            .w_full()
            .gap(px(3.))
            .child(
                row()
                    .w_full()
                    .items_baseline()
                    .justify_between()
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(9.5)))
                    .child(div().text_color(rgb(colors.muted)).child("MEMORY · BY AGENT"))
                    .child(
                        row()
                            .gap(px(4.))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(colors.text))
                                    .child(format_bytes_compact(snap.mem_used_bytes)),
                            )
                            .child(div().text_color(rgb(cyan)).child(if snap.swap_used_bytes > 0 {
                                format!(
                                    "of {} · swap {}",
                                    format_bytes_compact(snap.mem_total_bytes),
                                    format_bytes_compact(snap.swap_used_bytes)
                                )
                            } else {
                                format!("of {}", format_bytes_compact(snap.mem_total_bytes))
                            })),
                    ),
            )
            .child(rex_stacked_bar(mem_segs, 0.90, colors.quiet, colors.red))
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(9.)))
                    .text_color(rgb(colors.quiet))
                    .child(
                        row()
                            .items_center()
                            .gap(px(7.))
                            .child(
                                row()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(div().size(px(6.)).bg(rgb(metric_accent(colors, MonitorSort::Cpu))))
                                    .child(format!("agents {}", format_bytes_compact(snap.mem_agents_bytes))),
                            )
                            .child(
                                row()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(div().size(px(6.)).bg(rgb(rest_color)))
                                    .child(format!("rest {}", format_bytes_compact(mem_rest))),
                            )
                            .child(format!("cached {}", format_bytes_compact(snap.mem_cached_bytes))),
                    )
                    .child("high 90% ▲"),
            );

        col().w_full().gap(px(9.)).child(cpu_block).child(mem_block)
    }

    fn rex_list_section(
        &self,
        colors: Palette,
        snap: &crate::monitor::MonitorSnapshot,
        sort: MonitorSort,
        view_mode: MonitorViewMode,
        cx: &mut Context<Self>,
    ) -> Div {
        let cyan = cyan_accent(colors);
        let title = match view_mode {
            MonitorViewMode::Agents => format!("AGENTS BY {}", sort.label()),
            MonitorViewMode::Processes => format!("PROCESSES BY {}", sort.label()),
        };
        let count_label = match view_mode {
            MonitorViewMode::Agents => format!("{} agents", snap.total_agents),
            MonitorViewMode::Processes => format!("{} processes", snap.total_processes),
        };

        let mut frame = col()
            .w_full()
            .py(px(6.))
            .px(px(6.))
            .gap(px(2.))
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(colors.row_border));

        let header = row()
            .w_full()
            .px(px(4.))
            .pb(px(4.))
            .items_center()
            .justify_between()
            .gap(px(6.))
            .child(
                row()
                    .id("monitor-toggle-view")
                    .gap(px(5.))
                    .items_center()
                    .cursor_pointer()
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.monitor_view_mode = s.monitor_view_mode.toggle();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(9.5)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(cyan))
                            .child(title),
                    )
                    .child(
                        div()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(8.5)))
                            .text_color(rgb(colors.quiet))
                            .child(count_label),
                    ),
            )
            .child(
                row()
                    .gap(px(4.))
                    .items_center()
                    .child(
                        div()
                            .id("monitor-pill-view")
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(3.))
                            .border_1()
                            .border_color(rgb(colors.row_border))
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(8.5)))
                            .text_color(rgb(colors.muted))
                            .cursor_pointer()
                            .hover(|s| s.text_color(rgb(colors.text)))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.monitor_view_mode = s.monitor_view_mode.toggle();
                                cx.notify();
                            }))
                            .child(match view_mode {
                                MonitorViewMode::Agents => "procs",
                                MonitorViewMode::Processes => "agents",
                            }),
                    )
                    .child(
                        div()
                            .id("monitor-pill-sort")
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(3.))
                            .border_1()
                            .border_color(rgb(colors.row_border))
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(8.5)))
                            .text_color(rgb(colors.muted))
                            .cursor_pointer()
                            .hover(|s| s.text_color(rgb(colors.text)))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.monitor_sort = match s.monitor_sort {
                                    MonitorSort::Cpu => MonitorSort::Memory,
                                    _ => MonitorSort::Cpu,
                                };
                                cx.notify();
                            }))
                            .child(match sort {
                                MonitorSort::Cpu => "cpu",
                                _ => "mem",
                            }),
                    ),
            );

        frame = frame.child(header);

        match view_mode {
            MonitorViewMode::Agents => {
                let mut sorted: Vec<&AgentGroup> = snap.groups.iter().collect();
                sorted.sort_by(|a, b| match sort {
                    MonitorSort::Cpu => b
                        .cpu_pct
                        .total_cmp(&a.cpu_pct)
                        .then_with(|| b.mem_bytes.cmp(&a.mem_bytes)),
                    MonitorSort::Memory => b
                        .mem_bytes
                        .cmp(&a.mem_bytes)
                        .then_with(|| b.cpu_pct.total_cmp(&a.cpu_pct)),
                    MonitorSort::Power => b
                        .power_watts
                        .total_cmp(&a.power_watts)
                        .then_with(|| b.cpu_pct.total_cmp(&a.cpu_pct)),
                    MonitorSort::Disk => b
                        .disk_total_bps()
                        .total_cmp(&a.disk_total_bps())
                        .then_with(|| b.mem_bytes.cmp(&a.mem_bytes)),
                });

                let max_val = sorted
                    .iter()
                    .map(|g| group_metric(g, sort))
                    .fold(0.0_f64, f64::max)
                    .max(1.0);

                for g in sorted {
                    let pid = g.root_pid;
                    let selected = self.monitor_selected == Some(pid);
                    let expanded = self.monitor_expanded.contains(&pid);
                    let has_kids = g.children.len() > 1;
                    let accent = group_color(colors, g.kind, g.color_slot);
                    let val = group_metric(g, sort);
                    let val_str = format_group_metric(g, sort);
                    let spark = group_history(g, sort);
                    let share = (val / max_val).clamp(0.0, 1.0) as f32;

                    let chevron = if has_kids {
                        div()
                            .id(("monitor-expand", pid))
                            .w(px(11.))
                            .flex_shrink_0()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(9.5)))
                            .text_color(rgb(colors.muted))
                            .cursor_pointer()
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if !s.monitor_expanded.remove(&pid) {
                                    s.monitor_expanded.insert(pid);
                                }
                                cx.notify();
                            }))
                            .child(if expanded { "▾" } else { "▸" })
                            .into_any_element()
                    } else {
                        div().w(px(11.)).flex_shrink_0().into_any_element()
                    };

                    frame = frame.child(
                        self.rex_row(
                            colors,
                            ("monitor-group", pid),
                            pid,
                            selected,
                            Some(chevron),
                            accent,
                            None,
                            g.label.clone(),
                            share,
                            val_str,
                            spark,
                            sort == MonitorSort::Memory,
                            g.cpu_delta_10s,
                            cx,
                        ),
                    );

                    if expanded && has_kids {
                        let mut kids = g.children.clone();
                        kids.sort_by(|a, b| proc_metric(b, sort).total_cmp(&proc_metric(a, sort)));
                        for child in kids.into_iter().take(10) {
                            let c_pid = child.pid;
                            let c_sel = self.monitor_selected == Some(c_pid);
                            let c_val = format_proc_metric(&child, sort);
                            let c_share = (proc_metric(&child, sort) / max_val).clamp(0.0, 1.0) as f32;
                            let c_spark = proc_history(&child, sort);
                            frame = frame.child(
                                row()
                                    .id(("monitor-child", c_pid))
                                    .w_full()
                                    .pl(px(20.))
                                    .pr(px(4.))
                                    .py(px(2.5))
                                    .gap(px(5.))
                                    .items_center()
                                    .cursor_pointer()
                                    .when(c_sel, |s| {
                                        s.bg(rgb(colors.selected))
                                            .border_l_2()
                                            .border_color(rgb(cyan))
                                    })
                                    .hover(|s| s.bg(rgb(colors.hover)))
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.monitor_selected = Some(c_pid);
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .font_family(crate::theme::mono())
                                            .text_size(px(crate::theme::scaled_ui(9.5)))
                                            .text_color(rgb(colors.muted))
                                            .truncate()
                                            .child(format!("{} :{}", child.name, child.pid)),
                                    )
                                    .child(thin_share_line(c_share, accent, colors.row_border))
                                    .child(
                                        div()
                                            .w(px(42.))
                                            .flex_shrink_0()
                                            .text_right()
                                            .font_family(crate::theme::mono())
                                            .text_size(px(crate::theme::scaled_ui(9.5)))
                                            .text_color(rgb(colors.text))
                                            .child(c_val),
                                    )
                                    .child(div().w(px(30.)).flex_shrink_0().child(
                                        dotted_sparkline(
                                            c_spark.to_vec(),
                                            accent,
                                            sort == MonitorSort::Memory,
                                            10.0,
                                            10,
                                        ),
                                    )),
                            );
                        }
                    }
                }
            }
            MonitorViewMode::Processes => {
                let mut procs: Vec<&ProcSample> = snap
                    .groups
                    .iter()
                    .flat_map(|g| g.children.iter())
                    .collect();
                procs.sort_by(|a, b| {
                    proc_metric(b, sort)
                        .total_cmp(&proc_metric(a, sort))
                        .then_with(|| b.mem_bytes.cmp(&a.mem_bytes))
                });
                let max_val = procs
                    .iter()
                    .map(|p| proc_metric(p, sort))
                    .fold(0.0_f64, f64::max)
                    .max(1.0);

                for p in procs.into_iter().take(12) {
                    let pid = p.pid;
                    let selected = self.monitor_selected == Some(pid);
                    let accent = colors.lane(p.color_slot);
                    let share = (proc_metric(p, sort) / max_val).clamp(0.0, 1.0) as f32;
                    let val_str = format_proc_metric(p, sort);
                    let spark = proc_history(p, sort);

                    frame = frame.child(self.rex_row(
                        colors,
                        ("monitor-proc", pid),
                        pid,
                        selected,
                        None,
                        accent,
                        Some(pid),
                        p.name.clone(),
                        share,
                        val_str,
                        spark,
                        sort == MonitorSort::Memory,
                        p.cpu_delta_10s,
                        cx,
                    ));
                }
            }
        }

        frame
    }

    #[allow(clippy::too_many_arguments)]
    fn rex_row(
        &self,
        colors: Palette,
        id: (&'static str, u32),
        pid: u32,
        selected: bool,
        leading: Option<AnyElement>,
        accent: u32,
        pid_col: Option<u32>,
        name: String,
        share: f32,
        val_str: String,
        spark: &[f64],
        zoom_spark: bool,
        delta: Option<f64>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let cyan = cyan_accent(colors);
        row()
            .id(id)
            .w_full()
            .px(px(4.))
            .py(px(3.5))
            .gap(px(5.))
            .items_center()
            .cursor_pointer()
            .border_l_2()
            .border_color(if selected {
                hsla_alpha(cyan, 1.0)
            } else {
                Hsla::transparent_black()
            })
            .when(selected, |s| s.bg(hsla_alpha(cyan, if colors.dark { 0.12 } else { 0.1 })))
            .hover(|s| s.bg(rgb(colors.hover)))
            .on_click(cx.listener(move |s, _, _, cx| {
                s.monitor_selected = Some(pid);
                cx.notify();
            }))
            .children(leading)
            .child(div().size(px(6.)).flex_shrink_0().bg(rgb(accent)))
            .when_some(pid_col, |r, p| {
                r.child(
                    div()
                        .w(px(34.))
                        .flex_shrink_0()
                        .font_family(crate::theme::mono())
                        .text_size(px(crate::theme::scaled_ui(9.5)))
                        .text_color(rgb(colors.quiet))
                        .child(p.to_string()),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(10.)))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(rgb(colors.text))
                    .truncate()
                    .child(name),
            )
            .child(thin_share_line(share, accent, colors.row_border))
            .child(
                div()
                    .w(px(42.))
                    .flex_shrink_0()
                    .text_right()
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(9.5)))
                    .text_color(rgb(colors.text))
                    .child(val_str),
            )
            .child(div().w(px(30.)).flex_shrink_0().child(dotted_sparkline(
                spark.to_vec(),
                accent,
                zoom_spark,
                10.0,
                10,
            )))
            .when_some(delta, |r, d| {
                let up = d > 0.0;
                r.child(
                    div()
                        .flex_shrink_0()
                        .font_family(crate::theme::mono())
                        .text_size(px(crate::theme::scaled_ui(8.5)))
                        .text_color(rgb(if up { colors.amber } else { colors.green }))
                        .child(format!(
                            "{}{:+.0}%",
                            if up { "▲" } else { "▼" },
                            d
                        )),
                )
            })
    }

    fn rex_inspector_section(
        &self,
        colors: Palette,
        snap: &crate::monitor::MonitorSnapshot,
        sort: MonitorSort,
        view_mode: MonitorViewMode,
    ) -> Option<Div> {
        let cyan = cyan_accent(colors);
        let disk_accent = metric_accent(colors, MonitorSort::Disk);
        let pwr_accent = metric_accent(colors, MonitorSort::Power);

        // Find either the selected child process or the selected agent group.
        let sel_pid = self.monitor_selected;
        let selected_proc = if view_mode == MonitorViewMode::Processes {
            sel_pid.and_then(|pid| {
                snap.groups
                    .iter()
                    .flat_map(|g| g.children.iter())
                    .find(|p| p.pid == pid)
            })
        } else {
            None
        };

        let (title, status, cpu, peak, mem, power, threads, rd, wr, procs_count, history) =
            if let Some(p) = selected_proc {
                let hist = match sort {
                    MonitorSort::Cpu | MonitorSort::Power => p.cpu_history.clone(),
                    MonitorSort::Memory => p.mem_history.clone(),
                    MonitorSort::Disk => p.disk_history.clone(),
                };
                (
                    format!("{} · pid {}", p.name, p.pid),
                    if p.uptime_secs > 0 {
                        format!("running {}", format_uptime(p.uptime_secs))
                    } else {
                        "active".into()
                    },
                    p.cpu_pct,
                    p.peak_cpu_pct,
                    p.mem_bytes,
                    p.power_watts,
                    p.threads,
                    p.disk_read_bps,
                    p.disk_write_bps,
                    1usize,
                    hist,
                )
            } else {
                let g = sel_pid
                    .and_then(|pid| {
                        snap.groups
                            .iter()
                            .find(|g| g.root_pid == pid || g.children.iter().any(|c| c.pid == pid))
                    })
                    .or_else(|| snap.groups.first())?;
                let hist = match sort {
                    MonitorSort::Cpu => g.cpu_history.clone(),
                    MonitorSort::Memory => g.mem_history.clone(),
                    MonitorSort::Power => g.power_history.clone(),
                    MonitorSort::Disk => g.disk_history.clone(),
                };
                (
                    format!("{} · pid {}", g.label, g.root_pid),
                    if g.uptime_secs > 0 {
                        format!("running {}", format_uptime(g.uptime_secs))
                    } else {
                        g.kind.badge().into()
                    },
                    g.cpu_pct,
                    g.peak_cpu_pct,
                    g.mem_bytes,
                    g.power_watts,
                    g.threads,
                    g.disk_read_bps,
                    g.disk_write_bps,
                    g.process_count,
                    hist,
                )
            };

        let raw_peak = history.iter().copied().fold(0.0_f64, f64::max);
        let peak_label = match sort {
            MonitorSort::Cpu => format_pct(raw_peak.max(10.0)),
            MonitorSort::Memory => format!("{:.0}M", raw_peak.max(1.0)),
            MonitorSort::Power => format_watts(raw_peak.max(0.1)),
            MonitorSort::Disk => format_rate_compact(raw_peak.max(1024.0)),
        };

        Some(
            col()
                .w_full()
                .p(px(8.))
                .gap(px(5.))
                .rounded(px(4.))
                .border_1()
                .border_color(rgb(colors.row_border))
                .child(
                    row()
                        .w_full()
                        .items_baseline()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(10.)))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text))
                                .truncate()
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(9.)))
                                .text_color(rgb(cyan))
                                .child(status),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .flex_wrap()
                        .gap(px(8.))
                        .font_family(crate::theme::mono())
                        .text_size(px(crate::theme::scaled_ui(9.5)))
                        .child(kv_pair("CPU", format_pct(cpu), cyan, colors.text))
                        .child(kv_pair("PEAK", format_pct(peak), colors.quiet, colors.text))
                        .child(kv_pair("MEM", format_bytes_compact(mem), cyan, colors.text))
                        .child(kv_pair("PWR", format_watts(power), pwr_accent, colors.text))
                        .child(kv_pair("THR", threads.to_string(), colors.quiet, colors.text)),
                )
                .child(
                    col()
                        .w_full()
                        .gap(px(2.))
                        .child(
                            div()
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(8.5)))
                                .text_color(rgb(colors.quiet))
                                .child(peak_label),
                        )
                        .child(rex_detail_chart(
                            history,
                            sort,
                            colors.dark,
                            colors.quiet,
                            colors.red,
                            46.0,
                        ))
                        .child(
                            row()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(8.5)))
                                .child(div().text_color(rgb(colors.quiet)).child("-60s"))
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(metric_accent(colors, sort)))
                                        .child(sort.label()),
                                )
                                .child(div().text_color(rgb(colors.quiet)).child("now")),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .pt(px(2.))
                        .items_center()
                        .justify_between()
                        .font_family(crate::theme::mono())
                        .text_size(px(crate::theme::scaled_ui(9.)))
                        .child(
                            row()
                                .gap(px(6.))
                                .child(div().text_color(rgb(disk_accent)).child("DISK"))
                                .child(
                                    row()
                                        .gap(px(3.))
                                        .child(div().text_color(rgb(colors.quiet)).child("read"))
                                        .child(
                                            div()
                                                .text_color(rgb(colors.text))
                                                .child(format_rate_compact(rd)),
                                        ),
                                )
                                .child(
                                    row()
                                        .gap(px(3.))
                                        .child(div().text_color(rgb(colors.quiet)).child("write"))
                                        .child(
                                            div()
                                                .text_color(rgb(colors.text))
                                                .child(format_rate_compact(wr)),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .text_color(rgb(colors.quiet))
                                .child(format!(
                                    "{procs_count} proc{} · {} free",
                                    if procs_count == 1 { "" } else { "s" },
                                    format_bytes_compact(snap.disk_avail_bytes)
                                )),
                        ),
                ),
        )
    }

    fn rex_events_section(
        &self,
        colors: Palette,
        snap: &crate::monitor::MonitorSnapshot,
    ) -> Div {
        let cyan = cyan_accent(colors);
        let mut frame = col()
            .w_full()
            .p(px(7.))
            .gap(px(3.))
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(colors.row_border))
            .child(
                div()
                    .pb(px(2.))
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(9.)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(cyan))
                    .child("EVENTS"),
            );

        if snap.events.is_empty() {
            return frame.child(
                div()
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(9.)))
                    .text_color(rgb(colors.quiet))
                    .child("waiting for first sample…"),
            );
        }

        // Collapse consecutive identical warnings/events into a single row with ×N.
        let mut grouped: Vec<(&crate::monitor::MonitorEvent, usize)> = Vec::new();
        for ev in &snap.events {
            if let Some((prev, count)) = grouped.last_mut()
                && prev.kind == ev.kind
                && prev.subject == ev.subject
                && prev.detail == ev.detail
            {
                *count += 1;
            } else {
                grouped.push((ev, 1));
            }
            if grouped.len() >= 5 {
                break;
            }
        }
        for (ev, count) in grouped {
            let (glyph, g_color, detail_color) = match ev.kind {
                EventKind::Spike => ("▲", colors.amber, colors.amber),
                EventKind::Port => ("◆", cyan, cyan),
                EventKind::Info => ("●", metric_accent(colors, MonitorSort::Cpu), colors.muted),
            };
            frame = frame.child(
                row()
                    .w_full()
                    .gap(px(5.))
                    .items_baseline()
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(9.)))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(colors.quiet))
                            .child(ev.time.clone()),
                    )
                    .child(div().flex_shrink_0().text_color(rgb(g_color)).child(glyph))
                    .child(
                        div()
                            .text_color(rgb(colors.text))
                            .truncate()
                            .child(ev.subject.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(detail_color))
                            .child(ev.detail.clone()),
                    )
                    .when(count > 1, |r| {
                        r.child(
                            div()
                                .flex_shrink_0()
                                .px(px(4.))
                                .rounded(px(3.))
                                .bg(hsla_alpha(colors.border, 0.45))
                                .text_size(px(crate::theme::scaled_ui(8.)))
                                .text_color(rgb(colors.muted))
                                .child(format!("×{count}")),
                        )
                    }),
            );
        }

        frame
    }
}

fn thin_share_line(share: f32, accent: u32, track: u32) -> Div {
    div()
        .w(px(28.))
        .h(px(1.5))
        .flex_shrink_0()
        .bg(rgb(track))
        .overflow_hidden()
        .child(div().h_full().w(relative(share.clamp(0.0, 1.0))).bg(rgb(accent)))
}

fn kv_pair(k: &'static str, v: String, k_color: u32, v_color: u32) -> Div {
    row()
        .gap(px(3.))
        .child(div().text_color(rgb(k_color)).child(k))
        .child(div().text_color(rgb(v_color)).child(v))
}

fn split_num_unit(s: &str) -> (String, String) {
    if let Some((a, b)) = s.split_once(' ') {
        (a.to_string(), b.to_string())
    } else if let Some(stripped) = s.strip_suffix('%') {
        (stripped.to_string(), "%".to_string())
    } else {
        (s.to_string(), String::new())
    }
}

fn group_metric(g: &AgentGroup, sort: MonitorSort) -> f64 {
    match sort {
        MonitorSort::Cpu => g.cpu_pct,
        MonitorSort::Memory => g.mem_bytes as f64,
        MonitorSort::Power => g.power_watts,
        MonitorSort::Disk => g.disk_total_bps(),
    }
}

fn format_group_metric(g: &AgentGroup, sort: MonitorSort) -> String {
    match sort {
        MonitorSort::Cpu => format_pct(g.cpu_pct),
        MonitorSort::Memory => format_bytes_compact(g.mem_bytes),
        MonitorSort::Power => format_watts(g.power_watts),
        MonitorSort::Disk => format_rate_compact(g.disk_total_bps()),
    }
}

fn group_history(g: &AgentGroup, sort: MonitorSort) -> &[f64] {
    match sort {
        MonitorSort::Cpu => &g.cpu_history,
        MonitorSort::Memory => &g.mem_history,
        MonitorSort::Power => &g.power_history,
        MonitorSort::Disk => &g.disk_history,
    }
}

fn proc_metric(p: &ProcSample, sort: MonitorSort) -> f64 {
    match sort {
        MonitorSort::Cpu => p.cpu_pct,
        MonitorSort::Memory => p.mem_bytes as f64,
        MonitorSort::Power => p.power_watts,
        MonitorSort::Disk => p.disk_total_bps(),
    }
}

fn format_proc_metric(p: &ProcSample, sort: MonitorSort) -> String {
    match sort {
        MonitorSort::Cpu => format_pct(p.cpu_pct),
        MonitorSort::Memory => format_bytes_compact(p.mem_bytes),
        MonitorSort::Power => format_watts(p.power_watts),
        MonitorSort::Disk => format_rate_compact(p.disk_total_bps()),
    }
}

fn proc_history(p: &ProcSample, sort: MonitorSort) -> &[f64] {
    match sort {
        MonitorSort::Cpu | MonitorSort::Power => &p.cpu_history,
        MonitorSort::Memory => &p.mem_history,
        MonitorSort::Disk => &p.disk_history,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TraceSpan {
    kind: String,
    tag: &'static str,
    calls: u32,
    denied: u32,
    running: u32,
    est_tokens: u64,
}

fn est_tokens_from_chars(chars: usize) -> u64 {
    if chars == 0 {
        0
    } else {
        ((chars as u64) + 3) / 4
    }
}

fn changed_diff_chars(old: Option<&str>, new: &str) -> usize {
    let Some(old) = old else {
        return new.len();
    };
    if old == new {
        return 0;
    }
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let prefix = old_lines
        .iter()
        .zip(&new_lines)
        .take_while(|(a, b)| a == b)
        .count();
    let old_rem = &old_lines[prefix..];
    let new_rem = &new_lines[prefix..];
    let suffix = old_rem
        .iter()
        .rev()
        .zip(new_rem.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old_mid = &old_rem[..old_rem.len() - suffix];
    let new_mid = &new_rem[..new_rem.len() - suffix];
    if old_mid.is_empty() {
        return new_mid.iter().map(|l| l.len() + 1).sum();
    }
    if new_mid.is_empty() {
        return old_mid.iter().map(|l| l.len() + 1).sum();
    }
    similar::TextDiff::from_slices(old_mid, new_mid)
        .iter_all_changes()
        .filter(|c| c.tag() != similar::ChangeTag::Equal)
        .map(|c| c.value().len() + 1)
        .sum()
}

fn short_tool_tag(kind: &'static str) -> &'static str {
    match kind {
        "Read" => "read",
        "Edit" => "edit",
        "Delete" => "del",
        "Move" => "move",
        "Search" => "srch",
        "Run" | "Execute" => "run",
        "Fetch" => "web",
        "Think" => "think",
        _ => "tool",
    }
}

fn build_step_spans(blocks: &[crate::model::Block]) -> (Vec<TraceSpan>, u32) {
    let mut spans = Vec::new();
    let mut failed_count: u32 = 0;
    for block in blocks {
        match block {
            crate::model::Block::Thought(text) => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    spans.push(TraceSpan {
                        kind: "Thinking".to_string(),
                        tag: "think",
                        calls: 1,
                        denied: 0,
                        running: 0,
                        est_tokens: est_tokens_from_chars(trimmed.len()),
                    });
                }
            }
            crate::model::Block::Tool(t) => {
                let kind_label = crate::model::kind_name(t.kind);
                let title = if t.title.trim().is_empty() {
                    kind_label.to_string()
                } else {
                    let mut lines = t.title.lines().map(str::trim).filter(|l| !l.is_empty());
                    match (lines.next(), lines.next()) {
                        (Some(first), Some(_)) => format!("{first} …"),
                        (Some(first), None) => first.to_string(),
                        (None, _) => kind_label.to_string(),
                    }
                };
                let is_failed = t.status == crate::agent::Status::Failed;
                let is_running = matches!(
                    t.status,
                    crate::agent::Status::Pending | crate::agent::Status::Running
                );
                if is_failed {
                    failed_count += 1;
                }
                let diff_chars: usize = t
                    .diffs
                    .iter()
                    .map(|d| changed_diff_chars(d.old.as_deref(), &d.new))
                    .sum();
                let est = est_tokens_from_chars(title.len() + t.output.len() + diff_chars);
                spans.push(TraceSpan {
                    kind: title,
                    tag: short_tool_tag(kind_label),
                    calls: 1,
                    denied: u32::from(is_failed),
                    running: u32::from(is_running),
                    est_tokens: est,
                });
            }
            crate::model::Block::Text(text) => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    spans.push(TraceSpan {
                        kind: "Response".to_string(),
                        tag: "out",
                        calls: 1,
                        denied: 0,
                        running: 0,
                        est_tokens: est_tokens_from_chars(trimmed.len()),
                    });
                }
            }
            _ => {}
        }
    }
    (spans, failed_count)
}

fn split_completed_turn_blocks(blocks: &[crate::model::Block]) -> Vec<&[crate::model::Block]> {
    let mut chunks = Vec::new();
    let mut start = 0;
    for (i, b) in blocks.iter().enumerate() {
        if matches!(b, crate::model::Block::TurnEnded { .. }) {
            chunks.push(&blocks[start..i]);
            start = i + 1;
        }
    }
    chunks
}

#[derive(Clone, Debug, PartialEq)]
struct TraceSummary {
    thread_id: u64,
    turn_index: usize,
    thread_title: String,
    model: String,
    started_at: i64,
    duration_ms: u64,
    tokens: u64,
    token_breakdown: Option<crate::agent::Tokens>,
    cost: f64,
    denied: u32,
    stop: &'static str,
    is_live: bool,
    spans: Vec<TraceSpan>,
}

impl TraceSummary {
    fn is_error(&self) -> bool {
        matches!(self.stop, "failed" | "refused" | "limit")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AlertLevel {
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TraceAlert {
    level: AlertLevel,
    subject: String,
    message: String,
}

fn collect_agent_traces(
    projects: &[crate::model::Project],
    now_ms: i64,
) -> (Vec<TraceSummary>, Vec<TraceAlert>) {
    let mut traces = Vec::new();
    for proj in projects {
        for thread in &proj.threads {
            let title = if thread.title.trim().is_empty() {
                "Untitled".to_string()
            } else {
                thread.title.to_string()
            };
            let thread_model = thread
                .settings
                .iter()
                .find(|s| s.id == "model")
                .map(|s| s.current.clone())
                .unwrap_or_else(|| "model".to_string());

            let turn_chunks = if !thread.unloaded {
                split_completed_turn_blocks(&thread.blocks)
            } else {
                Vec::new()
            };

            for (idx, rec) in thread.turn_history.iter().enumerate() {
                let model = rec
                    .models
                    .first()
                    .map(|(m, _)| m.clone())
                    .unwrap_or_else(|| thread_model.clone());
                let duration_ms = rec.ended_at.saturating_sub(rec.started_at).max(0) as u64;
                let spans = if let Some(chunk) = turn_chunks.get(idx) {
                    let (step_spans, _) = build_step_spans(chunk);
                    if step_spans.is_empty() {
                        rec.tools
                            .iter()
                            .map(|(kind, calls, denied)| TraceSpan {
                                kind: kind.clone(),
                                tag: "tool",
                                calls: *calls,
                                denied: *denied,
                                running: 0,
                                est_tokens: 0,
                            })
                            .collect()
                    } else {
                        step_spans
                    }
                } else {
                    rec.tools
                        .iter()
                        .map(|(kind, calls, denied)| TraceSpan {
                            kind: kind.clone(),
                            tag: "tool",
                            calls: *calls,
                            denied: *denied,
                            running: 0,
                            est_tokens: 0,
                        })
                        .collect()
                };
                traces.push(TraceSummary {
                    thread_id: thread.id as u64,
                    turn_index: idx,
                    thread_title: title.clone(),
                    model,
                    started_at: rec.started_at,
                    duration_ms,
                    tokens: rec.tokens.total(),
                    token_breakdown: Some(rec.tokens),
                    cost: rec.cost,
                    denied: rec.denied,
                    stop: rec.stop,
                    is_live: false,
                    spans,
                });
            }

            // Include the currently running/waiting turn so the Traces view updates live.
            if thread.state.busy() {
                let turn_blocks = thread.current_turn_blocks();
                let earliest_msg = turn_blocks.iter().find_map(|b| match b {
                    crate::model::Block::User(m) => m.at,
                    _ => None,
                });
                let (spans, failed_count) = build_step_spans(turn_blocks);
                let started_at = earliest_msg
                    .or(thread.active_at)
                    .unwrap_or(now_ms);
                let duration_ms = now_ms.saturating_sub(started_at).max(0) as u64;
                let live_stop = match thread.state {
                    crate::model::ThreadState::Waiting => "waiting",
                    _ => "running",
                };
                traces.push(TraceSummary {
                    thread_id: thread.id as u64,
                    turn_index: thread.turn_history.len(),
                    thread_title: title,
                    model: thread_model,
                    started_at,
                    duration_ms,
                    tokens: thread.usage.map_or(0, |(used, _)| used),
                    token_breakdown: None,
                    cost: thread.cost.as_ref().map_or(0.0, |(c, _)| *c),
                    denied: failed_count,
                    stop: live_stop,
                    is_live: true,
                    spans,
                });
            }
        }
    }

    traces.sort_by(|a, b| {
        b.is_live
            .cmp(&a.is_live)
            .then_with(|| b.started_at.cmp(&a.started_at))
    });

    let baseline_cost = if traces.is_empty() {
        0.0
    } else {
        let mut costs: Vec<f64> = traces.iter().map(|t| t.cost).collect();
        costs.sort_by(|a, b| a.total_cmp(b));
        costs[(costs.len() - 1) / 2]
    };

    let mut alerts = Vec::new();
    for tr in traces.iter().take(25) {
        let subject = format!("{} #{}", tr.thread_title, tr.turn_index + 1);
        if tr.is_error() {
            alerts.push(TraceAlert {
                level: AlertLevel::Error,
                subject: subject.clone(),
                message: format!("turn {}", tr.stop),
            });
        }
        if tr.denied > 0 {
            alerts.push(TraceAlert {
                level: AlertLevel::Error,
                subject: subject.clone(),
                message: format!("{} tool call(s) denied", tr.denied),
            });
        }
        if tr.cost >= 0.05 && (baseline_cost <= 0.0 || tr.cost >= baseline_cost * 2.0) {
            alerts.push(TraceAlert {
                level: AlertLevel::Warn,
                subject: subject.clone(),
                message: format!("cost spike ${:.3}", tr.cost),
            });
        }
        if tr.duration_ms >= 60_000 {
            alerts.push(TraceAlert {
                level: AlertLevel::Warn,
                subject: subject.clone(),
                message: format!("slow turn {}", format_duration_ms(tr.duration_ms)),
            });
        }
        let mut tag_counts: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
        for sp in &tr.spans {
            if sp.tag != "think" && sp.tag != "out" {
                let entry = tag_counts.entry(sp.tag).or_insert(0);
                *entry += sp.calls;
            }
        }
        for (tag, count) in tag_counts {
            if count >= 4 {
                alerts.push(TraceAlert {
                    level: AlertLevel::Warn,
                    subject: subject.clone(),
                    message: format!("possible loop: {tag} ×{count}"),
                });
            }
        }
    }

    (traces, alerts)
}

fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// Strip leading `VAR=val` env assignments (including simple `$(...)` wrappers)
/// and shorten absolute file paths to basenames so command names stand out.
fn compact_span_label(raw: &str) -> String {
    let mut s = raw.trim();
    // Strip "File /abs/path/to/foo.rs" -> "foo.rs"
    if let Some(rest) = s.strip_prefix("File ") {
        if let Some(name) = std::path::Path::new(rest.trim())
            .file_name()
            .and_then(|n| n.to_str())
        {
            return name.to_string();
        }
    }
    // Strip leading VAR=... assignments (respecting balanced parentheses).
    loop {
        let eq = s.find('=');
        let first_space = s.find(char::is_whitespace);
        let Some(eq_pos) = eq else { break };
        if first_space.is_some_and(|sp| sp < eq_pos) {
            break;
        }
        let key = &s[..eq_pos];
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            break;
        }
        let rest = &s[eq_pos + 1..];
        let mut depth = 0i32;
        let mut in_single = false;
        let mut in_double = false;
        let mut end = rest.len();
        for (idx, ch) in rest.char_indices() {
            match ch {
                '\'' if !in_double => in_single = !in_single,
                '"' if !in_single => in_double = !in_double,
                '(' if !in_single && !in_double => depth += 1,
                ')' if !in_single && !in_double && depth > 0 => depth -= 1,
                c if c.is_whitespace() && !in_single && !in_double && depth == 0 => {
                    end = idx;
                    break;
                }
                _ => {}
            }
        }
        let after = rest[end..].trim_start();
        if after.is_empty() {
            break;
        }
        s = after;
    }
    s.to_string()
}

/// Extract [`crate::trace_learning::TurnMetrics`] for the most recently
/// completed turn in `thread`, reusing the SPANS step builder.
pub(super) fn latest_turn_metrics(
    thread: &crate::model::Thread,
) -> Option<crate::trace_learning::TurnMetrics> {
    let rec = thread.turn_history.last()?;
    let idx = thread.turn_history.len() - 1;
    let turn_chunks = if !thread.unloaded {
        split_completed_turn_blocks(&thread.blocks)
    } else {
        Vec::new()
    };
    let raw_spans: Vec<(String, &'static str, u32, u32, u64)> =
        if let Some(chunk) = turn_chunks.get(idx) {
            let (step_spans, _) = build_step_spans(chunk);
            if step_spans.is_empty() {
                rec.tools
                    .iter()
                    .map(|(kind, calls, denied)| (kind.clone(), "tool", *calls, *denied, 0))
                    .collect()
            } else {
                step_spans
                    .into_iter()
                    .map(|sp| (sp.kind, sp.tag, sp.calls, sp.denied, sp.est_tokens))
                    .collect()
            }
        } else {
            rec.tools
                .iter()
                .map(|(kind, calls, denied)| (kind.clone(), "tool", *calls, *denied, 0))
                .collect()
        };
    Some(crate::trace_learning::metrics_from_record_and_spans(
        &thread.title,
        idx + 1,
        rec,
        &raw_spans,
    ))
}

/// Export a turn's trace and every step as structured Markdown for analysis.
fn format_trace_for_copy(tr: &TraceSummary) -> String {
    let tokens_line = match tr.token_breakdown.filter(|tb| tb.total() > 0) {
        Some(tb) => format!(
            "{} (in {}, out {}, cache read {}, cache write {})",
            format_compact_tokens(tr.tokens),
            format_compact_tokens(tb.input),
            format_compact_tokens(tb.output),
            format_compact_tokens(tb.cache_read),
            format_compact_tokens(tb.cache_write),
        ),
        None => format_compact_tokens(tr.tokens),
    };
    let mut out = format!(
        "# Turn #{} — {}\n- Model: {}\n- Status: {}\n- Duration: {}\n- Tokens (turn): {}\n- Cost: ${:.3}\n\n| # | Kind | Est. Tokens | Status | Step |\n|---|------|-------------|--------|------|\n",
        tr.turn_index + 1,
        tr.thread_title,
        tr.model,
        tr.stop,
        format_duration_ms(tr.duration_ms),
        tokens_line,
        tr.cost,
    );
    for (i, sp) in tr.spans.iter().enumerate() {
        let status = if sp.denied > 0 {
            "err"
        } else if sp.running > 0 {
            "live"
        } else {
            "ok"
        };
        let step = sp.kind.replace('|', "\\|");
        out.push_str(&format!(
            "| {} | {} | ~{} | {} | `{}` |\n",
            i + 1,
            sp.tag,
            sp.est_tokens,
            status,
            step
        ));
    }
    out
}

fn waterfall_row(
    colors: Palette,
    name: &str,
    tag: &'static str,
    start_frac: f32,
    width_frac: f32,
    bar_color: u32,
    meta: String,
) -> Div {
    row()
        .w_full()
        .gap(px(6.))
        .items_center()
        .font_family(crate::theme::mono())
        .text_size(px(crate::theme::scaled_ui(9.5)))
        .child(
            div()
                .w(px(110.))
                .flex_shrink_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .text_color(rgb(colors.text))
                .child(name.to_string()),
        )
        .child(
            div()
                .w(px(30.))
                .flex_shrink_0()
                .text_size(px(crate::theme::scaled_ui(8.)))
                .text_color(rgb(colors.quiet))
                .child(tag),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .h(px(6.))
                .rounded(px(2.))
                .bg(rgb(colors.row_border))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(start_frac.clamp(0.0, 0.94)))
                        .w(relative(width_frac.clamp(0.06, 1.0)))
                        .rounded(px(2.))
                        .bg(rgb(bar_color)),
                ),
        )
        .child(
            div()
                .w(px(48.))
                .flex_shrink_0()
                .text_right()
                .text_size(px(crate::theme::scaled_ui(8.5)))
                .text_color(rgb(colors.muted))
                .child(meta),
        )
}

#[cfg(test)]
mod trace_tests {
    use super::*;
    use crate::model::{Project, Thread, TurnRecord};

    #[::core::prelude::v1::test]
    fn collect_agent_traces_flags_errors_loops_slow_turns_and_cost_spikes() {
        let mut proj = Project::chats();
        let mut t = Thread::new(10, 0);
        t.title = "Debug loop".into();
        t.turn_history.push(TurnRecord {
            started_at: 1_000,
            ended_at: 5_000,
            cost: 0.01,
            stop: "finished",
            tools: vec![("read".into(), 1, 0)],
            ..TurnRecord::default()
        });
        t.turn_history.push(TurnRecord {
            started_at: 10_000,
            ended_at: 80_000,
            cost: 0.25,
            denied: 1,
            stop: "failed",
            tools: vec![("shell".into(), 5, 1)],
            ..TurnRecord::default()
        });
        proj.threads.push(t);

        let (traces, alerts) = collect_agent_traces(&[proj], 100_000);
        assert_eq!(traces.len(), 2);
        assert_eq!(traces[0].turn_index, 1);
        assert!(traces[0].is_error());
        assert_eq!(traces[0].duration_ms, 70_000);
        assert!(alerts.iter().any(|a| a.message.contains("turn failed")));
        assert!(alerts.iter().any(|a| a.message.contains("denied")));
        assert!(alerts.iter().any(|a| a.message.contains("cost spike")));
        assert!(alerts.iter().any(|a| a.message.contains("slow turn")));
        assert!(alerts.iter().any(|a| a.message.contains("possible loop")));
    }

    #[::core::prelude::v1::test]
    fn format_helpers_produce_compact_labels() {
        assert_eq!(format_duration_ms(450), "450ms");
        assert_eq!(format_duration_ms(2_400), "2.4s");
        assert_eq!(format_duration_ms(125_000), "2m 5s");
        assert_eq!(format_compact_tokens(950), "950");
        assert_eq!(format_compact_tokens(12_400), "12.4k");
        assert_eq!(format_compact_tokens(1_500_000), "1.5M");
        assert_eq!(
            compact_span_label("PGPASS_PROD=$(kubectl get secret -o go-template) psql -h db"),
            "psql -h db"
        );
        assert_eq!(
            compact_span_label("KUBECONFIG=/Users/TT/.kube/cfg kubectl get pods"),
            "kubectl get pods"
        );
        assert_eq!(
            compact_span_label("File /Users/TT/Documents/app/src/main.rs"),
            "main.rs"
        );
    }

    #[::core::prelude::v1::test]
    fn changed_diff_chars_counts_only_modified_lines() {
        assert_eq!(changed_diff_chars(None, "hello\nworld"), 11);
        assert_eq!(changed_diff_chars(Some("same\nfile"), "same\nfile"), 0);

        let prefix = "unchanged line\n".repeat(100);
        let old = format!("{prefix}let x = 1;\n{prefix}");
        let new = format!("{prefix}let x = 2;\n{prefix}");
        let full_len = old.len() + new.len();
        let changed = changed_diff_chars(Some(&old), &new);
        assert!(changed < 40, "expected only changed lines, got {changed}");
        assert!(changed < full_len / 50);
    }

    #[::core::prelude::v1::test]
    fn format_trace_for_copy_includes_token_breakdown_when_present() {
        let tb = crate::agent::Tokens {
            input: 12_400,
            output: 4_200,
            cache_read: 1_400_000,
            cache_write: 38_100,
        };
        let tr = TraceSummary {
            thread_id: 1,
            turn_index: 28,
            thread_title: "Test".to_string(),
            model: "Gemini Hydrogen".to_string(),
            started_at: 0,
            duration_ms: 35_000,
            tokens: tb.total(),
            token_breakdown: Some(tb),
            cost: 0.0,
            denied: 0,
            stop: "finished",
            is_live: false,
            spans: vec![],
        };
        let md = format_trace_for_copy(&tr);
        assert!(md.contains(
            "- Tokens (turn): 1.5M (in 12.4k, out 4.2k, cache read 1.4M, cache write 38.1k)"
        ));
    }
}
