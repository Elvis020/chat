//! Live Agent & System Monitor tab in the right sidebar, modeled after the
//! flat hairline aesthetic of Rex Agent Monitor: borderless KPI columns with
//! fine dotted sparklines, dotted+hatched stacked CPU & Memory bars, an
//! Agents/Processes switchable list with 10s deltas, a 60-second stepped chart
//! inspector with live Disk read/write rates, and a timestamped Events feed.

use super::ui::*;
use super::*;
use crate::monitor::{
    AgentGroup, EventKind, GroupKind, MemoryPressure, MonitorSort, MonitorViewMode, ProcSample,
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
        let sort = self.monitor_sort;
        let view_mode = self.monitor_view_mode;
        let cyan = cyan_accent(colors);

        let waiting_threads = self
            .projects
            .iter()
            .flat_map(|p| p.threads.iter())
            .filter(|t| t.state.busy())
            .count();

        // 1. Flat Header: AGENTS / N agents · M processes  +  right status badge
        let (status_text, status_bg, status_fg) = match snap.pressure {
            MemoryPressure::Critical => ("▲ MEM CRITICAL".to_string(), colors.red_tint, colors.red),
            MemoryPressure::Warn => ("▲ MEM PRESSURE".to_string(), colors.amber_tint, colors.amber),
            MemoryPressure::Normal => {
                if waiting_threads > 0 {
                    (
                        format!("▲ {waiting_threads} ACTIVE"),
                        colors.amber_tint,
                        colors.amber,
                    )
                } else {
                    ("● LIVE".to_string(), colors.green_tint, colors.green)
                }
            }
        };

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
                            .child(format!(
                                "{} agents · {} procs",
                                snap.total_agents, snap.total_processes
                            )),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(6.))
                    .py(px(1.5))
                    .rounded(px(3.))
                    .bg(rgb(status_bg))
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(9.)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(status_fg))
                    .child(status_text),
            );

        // 2. Hero Tokens Used segmented-tick progress bar (from Revisit #1 & #2)
        let token_bar = self.rex_token_budget_section(colors, cx);

        // 3. Borderless 2-column KPI strip (CPU & MEMORY only; Power/Disk removed)
        let (cpu_num, cpu_unit) = split_num_unit(&format_pct(snap.agents_cpu_raw_pct));
        let (mem_num, mem_unit) = split_num_unit(&crate::monitor::format_bytes(snap.mem_agents_bytes));

        let kpi_strip = row()
            .w_full()
            .py(px(2.))
            .child(self.kpi_col(
                colors,
                MonitorSort::Cpu,
                false,
                "CPU",
                cpu_num,
                cpu_unit,
                &snap.cpu_history,
                false,
                cx,
            ))
            .child(self.kpi_col(
                colors,
                MonitorSort::Memory,
                true,
                "MEMORY",
                mem_num,
                mem_unit,
                &snap.mem_history,
                true,
                cx,
            ));

        // 4. Hairline-framed Agents / Processes list
        let list_box = self.rex_list_section(colors, snap, sort, view_mode, cx);

        // 5. Hairline-framed Selected Inspector + 60-second stepped chart
        let inspector = self.rex_inspector_section(colors, snap, sort, view_mode);

        // 6. Hairline-framed Live EVENTS feed (deduplicated)
        let events = self.rex_events_section(colors, snap);

        // 7. Clean footer with timestamp only
        let footer = row()
            .w_full()
            .pt(px(2.))
            .items_center()
            .justify_end()
            .font_family(crate::theme::mono())
            .text_size(px(crate::theme::scaled_ui(9.)))
            .text_color(rgb(colors.quiet))
            .child(snap.sampled_at.clone());

        col()
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .gap(px(9.))
            .child(header)
            .child(token_bar)
            .child(kpi_strip)
            .child(list_box)
            .children(inspector)
            .child(events)
            .child(footer)
            .children(self.usage_card(true, cx))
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
