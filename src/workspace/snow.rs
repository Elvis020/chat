//! Ambient snowfall across the chat pane, with a frosted snowbank along the
//! top rim of the composer card and a subtle corner frost crystal.
//!
//! Painted through a hitless GPUI canvas so clicks, drag-selection, hover cards,
//! and scrolling pass straight through untouched. Pauses when the window is in
//! the background or when reduced motion is enabled.

use std::{
    cell::RefCell,
    collections::HashMap,
    f32::consts::TAU,
    rc::Rc,
    time::Instant,
};

use gpui::*;

use crate::theme::Palette;

const FLAKES: usize = 48;
const BINS: usize = 56;
const CORNER_RADIUS: f32 = 16.;
const MAX_DRIFT: f32 = 6.5;
const SNOW_ABOVE_COMPOSER: f32 = 150.;
const SNOW_SIDE_PAD: f32 = 48.;
#[cfg(not(test))]
const TICK: std::time::Duration = std::time::Duration::from_millis(33);

#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 16) as u32
    }

    fn unit(&mut self) -> f32 {
        (self.next_u32() as f32) / (u32::MAX as f32)
    }

    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }
}

#[derive(Clone, Copy)]
struct Flake {
    /// Horizontal position normalized across the pane (`0..1`).
    x: f32,
    /// Vertical position normalized across the pane (`-0.06..1.05`).
    y: f32,
    /// Radius in logical pixels.
    radius: f32,
    /// Downward speed in logical pixels per second.
    speed: f32,
    /// Horizontal sway amplitude in logical pixels.
    sway_amp: f32,
    /// Horizontal sway angular speed in radians per second.
    sway_freq: f32,
    /// Phase offset for sway and subtle twinkle.
    phase: f32,
    /// Base opacity (`0..1`).
    alpha: f32,
    /// Whether this is a foreground flake that gets a soft glow.
    near: bool,
}

impl Flake {
    fn random(rng: &mut Rng, initial_y: bool) -> Self {
        let tier = rng.unit();
        let (radius, speed, sway_amp, alpha, near) = if tier < 0.44 {
            (
                rng.range(0.85, 1.35),
                rng.range(16., 24.),
                rng.range(5., 10.),
                rng.range(0.24, 0.40),
                false,
            )
        } else if tier < 0.80 {
            (
                rng.range(1.35, 2.05),
                rng.range(25., 36.),
                rng.range(9., 15.),
                rng.range(0.46, 0.68),
                false,
            )
        } else {
            (
                rng.range(2.05, 2.75),
                rng.range(37., 49.),
                rng.range(12., 18.),
                rng.range(0.72, 0.90),
                true,
            )
        };
        Self {
            x: rng.unit(),
            y: if initial_y { rng.range(-0.04, 0.98) } else { rng.range(-0.06, -0.01) },
            radius,
            speed,
            sway_amp,
            sway_freq: rng.range(0.65, 1.45),
            phase: rng.range(0., TAU),
            alpha,
            near,
        }
    }
}

pub(super) struct SnowState {
    rng: Rng,
    flakes: Vec<Flake>,
    /// Baseline snowbank height along the composer top rim.
    base_drift: [f32; BINS],
    /// Live accumulated snowbank height along the composer top rim.
    drift: [f32; BINS],
    elapsed: f32,
    last: Instant,
    #[cfg(not(test))]
    ticking: bool,
}

impl SnowState {
    pub(super) fn new() -> Self {
        let mut rng = Rng::new(0x510e_527f_9cb3_4a1d);
        let flakes = (0..FLAKES).map(|_| Flake::random(&mut rng, true)).collect();
        let mut base_drift = [0.; BINS];
        for (i, slot) in base_drift.iter_mut().enumerate() {
            let u = i as f32 / (BINS - 1) as f32;
            let wave = 0.55 * (u * TAU * 2.3 + 0.7).sin()
                + 0.35 * (u * TAU * 5.1 + 1.9).cos()
                + rng.range(-0.22, 0.22);
            *slot = (3.1 + wave).clamp(2.1, 4.4) * rim_taper(u);
        }
        Self {
            rng,
            flakes,
            base_drift,
            drift: base_drift,
            elapsed: 0.,
            last: Instant::now(),
            #[cfg(not(test))]
            ticking: false,
        }
    }

    fn advance(&mut self, pane: Bounds<Pixels>, composer: Option<Bounds<Pixels>>) {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32().min(0.08);
        self.last = now;
        if dt <= 0. {
            return;
        }
        self.step(dt, pane, composer);
    }

    fn step(&mut self, dt: f32, pane: Bounds<Pixels>, composer: Option<Bounds<Pixels>>) {
        self.elapsed += dt;
        let zone = snow_zone(pane, composer);
        let w = f32::from(zone.size.width).max(1.);
        let h = f32::from(zone.size.height).max(1.);
        let zone_left = f32::from(zone.left());
        let zone_top = f32::from(zone.top());

        // Gentle settling toward the baseline keeps the drift organic over hours.
        for i in 0..BINS {
            if self.drift[i] > self.base_drift[i] {
                self.drift[i] = (self.drift[i] - 0.025 * dt).max(self.base_drift[i]);
            }
        }

        let rim = composer.and_then(|c| {
            let cw = f32::from(c.size.width);
            (cw > CORNER_RADIUS * 2.5).then_some((
                f32::from(c.left()) + CORNER_RADIUS * 0.75,
                f32::from(c.right()) - CORNER_RADIUS * 0.75,
                f32::from(c.top()),
            ))
        });

        for flake in &mut self.flakes {
            flake.y += (flake.speed * dt) / h;
            let sway = (self.elapsed * flake.sway_freq + flake.phase).sin() * flake.sway_amp;
            let fx = zone_left + flake.x * w + sway;
            let fy = zone_top + flake.y * h;

            if let Some((rim_left, rim_right, rim_top)) = rim
                && fx >= rim_left
                && fx <= rim_right
            {
                let u = ((fx - rim_left) / (rim_right - rim_left)).clamp(0., 1.);
                let bin = ((u * (BINS - 1) as f32).round() as usize).min(BINS - 1);
                let crest = rim_top - self.drift[bin];
                if fy >= crest && fy <= rim_top + 14. {
                    let add = 0.28 * rim_taper(u);
                    self.drift[bin] = (self.drift[bin] + add).min(MAX_DRIFT * rim_taper(u));
                    if bin > 0 {
                        let u_prev = (bin - 1) as f32 / (BINS - 1) as f32;
                        self.drift[bin - 1] =
                            (self.drift[bin - 1] + add * 0.45).min(MAX_DRIFT * rim_taper(u_prev));
                    }
                    if bin + 1 < BINS {
                        let u_next = (bin + 1) as f32 / (BINS - 1) as f32;
                        self.drift[bin + 1] =
                            (self.drift[bin + 1] + add * 0.45).min(MAX_DRIFT * rim_taper(u_next));
                    }
                    *flake = Flake::random(&mut self.rng, false);
                    continue;
                }
            }

            if flake.y > 1.03 {
                *flake = Flake::random(&mut self.rng, false);
            }
        }
    }
}

/// Restricts snowfall to the band directly above and around the composer.
fn snow_zone(pane: Bounds<Pixels>, composer: Option<Bounds<Pixels>>) -> Bounds<Pixels> {
    let pane_left = f32::from(pane.left());
    let pane_top = f32::from(pane.top());
    let pane_right = f32::from(pane.right());
    let pane_bottom = f32::from(pane.bottom());

    match composer {
        Some(c) => {
            let left = (f32::from(c.left()) - SNOW_SIDE_PAD).max(pane_left);
            let right = (f32::from(c.right()) + SNOW_SIDE_PAD).min(pane_right);
            let top = (f32::from(c.top()) - SNOW_ABOVE_COMPOSER).max(pane_top);
            let bottom = f32::from(c.bottom()).min(pane_bottom).max(top + 1.);
            Bounds::from_corners(point(px(left), px(top)), point(px(right.max(left + 1.)), px(bottom)))
        }
        None => {
            let top = (pane_bottom - SNOW_ABOVE_COMPOSER).max(pane_top);
            Bounds::from_corners(point(px(pane_left), px(top)), point(px(pane_right), px(pane_bottom)))
        }
    }
}

/// Smoothly tapers snowbank thickness to zero over the rounded composer corners.
fn rim_taper(u: f32) -> f32 {
    let edge = u.min(1. - u);
    let t = (edge / 0.08).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

#[derive(IntoElement)]
pub(super) struct SnowField {
    colors: Palette,
    anchors: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
}

impl SnowField {
    pub(super) fn new(
        colors: Palette,
        anchors: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    ) -> Self {
        Self { colors, anchors }
    }
}

impl RenderOnce for SnowField {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state("chat-snow", cx, |_, _| SnowState::new());
        let colors = self.colors;
        let anchors = self.anchors;
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let composer = anchors.borrow().get("composer-box").copied();
                paint(&state, bounds, composer, colors, window, cx);
            },
        )
        .absolute()
        .inset_0()
    }
}

fn paint(
    state: &Entity<SnowState>,
    bounds: Bounds<Pixels>,
    composer: Option<Bounds<Pixels>>,
    colors: Palette,
    window: &mut Window,
    cx: &mut App,
) {
    #[cfg(test)]
    let _ = &window;
    let reduced = crate::motion::reduced();
    state.update(cx, |s, _| {
        if reduced {
            s.last = Instant::now();
        } else {
            s.advance(bounds, composer);
        }
    });

    let (flakes, drift, elapsed) = {
        let s = state.read(cx);
        (s.flakes.clone(), s.drift, s.elapsed)
    };

    let flake_rgb = if colors.dark { 0xf4f8ff } else { 0x6c87a8 };
    let base_color = Hsla::from(rgb(flake_rgb));

    if let Some(composer) = composer {
        paint_composer_drift(composer, &drift, colors, window);
    }

    let zone = snow_zone(bounds, composer);
    let w = f32::from(zone.size.width).max(1.);
    let h = f32::from(zone.size.height).max(1.);
    let left = f32::from(zone.left());
    let top = f32::from(zone.top());
    let right = f32::from(zone.right());
    let bottom = f32::from(zone.bottom());
    let fade_top = (h * 0.36).max(1.);

    for flake in &flakes {
        let sway = if reduced {
            0.
        } else {
            (elapsed * flake.sway_freq + flake.phase).sin() * flake.sway_amp
        };
        let x = left + flake.x * w + sway;
        let y = top + flake.y * h;
        if x < left - 4. || x > right + 4. || y < top || y > bottom + 4. {
            continue;
        }
        // Keep the interior of the composer clean if an initial flake spawned inside it.
        if let Some(c) = composer
            && x >= f32::from(c.left())
            && x <= f32::from(c.right())
            && y >= f32::from(c.top()) + 2.
            && y <= f32::from(c.bottom())
        {
            continue;
        }
        let top_t = ((y - top) / fade_top).clamp(0., 1.);
        let top_fade = top_t * top_t * (3. - 2. * top_t);
        let side_t = ((x - left).min(right - x) / 28.).clamp(0., 1.);
        let side_fade = side_t * side_t * (3. - 2. * side_t);
        let twinkle = if reduced {
            1.
        } else {
            0.9 + 0.1 * (elapsed * 1.9 + flake.phase).sin()
        };
        let alpha = (flake.alpha * twinkle * top_fade * side_fade).clamp(0., 1.);
        let r = flake.radius;
        if flake.near && colors.dark {
            let glow = r * 2.1;
            let glow_bounds = Bounds::new(
                point(px(x - glow), px(y - glow)),
                size(px(glow * 2.), px(glow * 2.)),
            );
            window.paint_quad(
                fill(glow_bounds, base_color.opacity(alpha * 0.14)).corner_radii(px(glow)),
            );
        }
        let node = Bounds::new(point(px(x - r), px(y - r)), size(px(r * 2.), px(r * 2.)));
        window.paint_quad(fill(node, base_color.opacity(alpha)).corner_radii(px(r)));
    }

    #[cfg(not(test))]
    if !reduced {
        schedule(state, window, cx);
    }
}

fn paint_composer_drift(
    composer: Bounds<Pixels>,
    drift: &[f32; BINS],
    colors: Palette,
    window: &mut Window,
) {
    let cw = f32::from(composer.size.width);
    if cw <= CORNER_RADIUS * 2.5 {
        return;
    }
    let left = f32::from(composer.left()) + CORNER_RADIUS * 0.65;
    let right = f32::from(composer.right()) - CORNER_RADIUS * 0.65;
    let top = f32::from(composer.top());
    let span = right - left;

    let snow_fill = if colors.dark {
        Hsla::from(rgb(0xeef5ff)).opacity(0.92)
    } else {
        Hsla::from(rgb(0xd4e3f6)).opacity(0.92)
    };
    let snow_glow = if colors.dark {
        Hsla::from(rgb(0xdbeafe)).opacity(0.18)
    } else {
        Hsla::from(rgb(0x8aa4c4)).opacity(0.22)
    };

    // Soft ambient frost halo along the top rim.
    let mut glow = PathBuilder::fill();
    glow.move_to(point(px(left), px(top + 2.5)));
    for (i, &h) in drift.iter().enumerate() {
        let u = i as f32 / (BINS - 1) as f32;
        glow.line_to(point(px(left + u * span), px(top - h - 1.8 * rim_taper(u))));
    }
    glow.line_to(point(px(right), px(top + 2.5)));
    glow.close();
    if let Ok(path) = glow.build() {
        window.paint_path(path, snow_glow);
    }

    // Crisp accumulated snowbank hugging the composer's top edge.
    let mut bank = PathBuilder::fill();
    bank.move_to(point(px(left), px(top + 1.2)));
    for (i, &h) in drift.iter().enumerate() {
        let u = i as f32 / (BINS - 1) as f32;
        bank.line_to(point(px(left + u * span), px(top - h)));
    }
    bank.line_to(point(px(right), px(top + 1.2)));
    bank.close();
    if let Ok(path) = bank.build() {
        window.paint_path(path, snow_fill);
    }

    // Tiny melt notches and settled snow beads along the ridge, like Antigravity's rim.
    let notch_color = Hsla::from(rgb(colors.background)).opacity(if colors.dark { 0.85 } else { 0.65 });
    for &(u, r) in &[
        (0.14_f32, 1.4_f32),
        (0.29, 1.8),
        (0.36, 1.2),
        (0.53, 1.6),
        (0.63, 2.1),
        (0.65, 1.3),
        (0.79, 1.5),
        (0.88, 1.3),
    ] {
        let bin = ((u * (BINS - 1) as f32).round() as usize).min(BINS - 1);
        let nx = left + u * span;
        let ny = top - drift[bin] + r * 0.35;
        let b = Bounds::new(point(px(nx - r), px(ny - r)), size(px(r * 2.), px(r * 2.)));
        window.paint_quad(fill(b, notch_color).corner_radii(px(r)));
    }

    // Subtle frost-crystal filaments inside the top-right corner of the composer.
    let frost_line = if colors.dark {
        Hsla::from(rgb(0xdbeafe)).opacity(0.13)
    } else {
        Hsla::from(rgb(0x6c87a8)).opacity(0.16)
    };
    let rx = f32::from(composer.right()) - 10.;
    let ry = top + 6.;
    let rays: &[[(f32, f32); 2]] = &[
        [(0., 0.), (-34., 10.)],
        [(-14., 4.), (-24., 15.)],
        [(0., 0.), (-20., 22.)],
        [(-9., 10.), (-18., 12.)],
        [(0., 0.), (-46., 3.)],
        [(-22., 1.5), (-31., 8.)],
    ];
    let mut crystal = PathBuilder::stroke(px(1.));
    for &[(x0, y0), (x1, y1)] in rays {
        crystal.move_to(point(px(rx + x0), px(ry + y0)));
        crystal.line_to(point(px(rx + x1), px(ry + y1)));
    }
    if let Ok(path) = crystal.build() {
        window.paint_path(path, frost_line);
    }
}

#[cfg(not(test))]
fn schedule(state: &Entity<SnowState>, window: &mut Window, cx: &mut App) {
    if state.update(cx, |s, _| std::mem::replace(&mut s.ticking, true)) {
        return;
    }
    let weak = state.downgrade();
    window
        .spawn(cx, async move |cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if weak.upgrade().is_none() {
                    return;
                }
                let active = cx.update(|window, _| window.is_window_active()).unwrap_or(false);
                if active {
                    let _ = weak.update(cx, |s, cx| {
                        s.ticking = false;
                        cx.notify();
                    });
                    return;
                }
            }
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::{BINS, SnowState, rim_taper};
    use gpui::{Bounds, point, px, size};

    #[test]
    fn rim_taper_vanishes_at_corners_and_holds_flat_in_center() {
        assert_eq!(rim_taper(0.), 0.);
        assert_eq!(rim_taper(1.), 0.);
        assert!((rim_taper(0.5) - 1.).abs() < 1e-6);
    }

    #[test]
    fn flakes_fall_and_deposit_onto_composer_rim() {
        let mut snow = SnowState::new();
        let pane = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(600.)));
        let composer = Bounds::new(point(px(100.), px(480.)), size(px(600.), px(96.)));

        let zone = super::snow_zone(pane, Some(composer));
        let zone_top = f32::from(zone.top());
        let zone_h = f32::from(zone.size.height);

        let mid_bin = BINS / 2;
        let before = snow.drift[mid_bin];
        snow.flakes[0].x = 0.5;
        snow.flakes[0].y = (475. - zone_top) / zone_h;
        snow.flakes[0].sway_amp = 0.;
        snow.flakes[0].speed = 60.;

        snow.step(0.1, pane, Some(composer));
        assert!(
            snow.drift[mid_bin] > before,
            "a flake landing on the composer top edge builds up the snowbank"
        );
        assert!(
            snow.flakes[0].y < 0.,
            "landed flake respawns above the top of the pane"
        );
    }
}
