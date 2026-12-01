//! Ultra-slim, native overlay vertical scrollbar for scrollable views.
//! Stays invisible at rest, appears smoothly while scrolling or hovering the
//! right edge, and supports thumb dragging and track click-to-jump.
use gpui::*;
use gpui_component::{ActiveTheme, scroll::ScrollbarHandle};
use std::{
    cell::Cell,
    panic::Location,
    rc::Rc,
    time::{Duration, Instant},
};

/// Invisible hit-zone width along the right edge for easy mouse grabbing.
const TRACK_WIDTH: f32 = 12.;
/// Vertical margin from the top and bottom of the scroll viewport.
const EDGE_MARGIN: f32 = 4.;
/// Minimum visual thumb height.
const MIN_THUMB: f32 = 28.;
/// Slim thumb width while scrolling.
const THUMB_WIDTH: f32 = 3.;
/// Slightly wider thumb width when hovered or dragged.
const THUMB_HOVER_WIDTH: f32 = 5.;
/// Inset from the right edge of the viewport.
const RIGHT_INSET: f32 = 3.;
const RIGHT_INSET_HOVER: f32 = 2.5;
/// How long the thumb stays visible after scrolling stops before fading out.
const HOLD_DURATION: Duration = Duration::from_millis(650);
/// Fade-out duration after the hold window.
const FADE_DURATION: Duration = Duration::from_millis(280);

#[derive(Clone, Copy)]
struct ScrollbarInner {
    hovered: bool,
    dragging: bool,
    drag_grab_y: f32,
    last_offset_y: f32,
    last_active: Option<Instant>,
    fade_wake_scheduled: bool,
    initialized: bool,
}

impl Default for ScrollbarInner {
    fn default() -> Self {
        Self {
            hovered: false,
            dragging: false,
            drag_grab_y: 0.,
            last_offset_y: 0.,
            last_active: None,
            fade_wake_scheduled: false,
            initialized: false,
        }
    }
}

#[derive(Clone, Default)]
struct ScrollbarState(Rc<Cell<ScrollbarInner>>);

/// Pure thumb geometry in pixels: `(top, height)` relative to track top, plus `max_scroll`.
fn thumb_geometry(viewport_h: f32, content_h: f32, offset_y: f32) -> Option<(f32, f32, f32)> {
    let max_scroll = content_h - viewport_h;
    if max_scroll <= 1. || viewport_h <= EDGE_MARGIN * 2. + 4. {
        return None;
    }
    let track_h = (viewport_h - EDGE_MARGIN * 2.).max(1.);
    let ratio = (viewport_h / content_h).clamp(0., 1.);
    let height = (track_h * ratio).max(MIN_THUMB).min(track_h);
    let scrolled = (-offset_y).clamp(0., max_scroll);
    let room = (track_h - height).max(0.);
    let top = EDGE_MARGIN + room * (scrolled / max_scroll);
    Some((top, height, max_scroll))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum OverlayPhase {
    Idle,
    Holding(Duration),
    Fading,
}

/// Overlay opacity in `0.0..=1.0`, plus its redraw scheduling state.
fn overlay_opacity(state: &ScrollbarInner, now: Instant) -> (f32, OverlayPhase) {
    if state.dragging || state.hovered {
        return (1., OverlayPhase::Idle);
    }
    let Some(last) = state.last_active else {
        return (0., OverlayPhase::Idle);
    };
    let elapsed = now.saturating_duration_since(last);
    if elapsed < HOLD_DURATION {
        return (1., OverlayPhase::Holding(HOLD_DURATION - elapsed));
    }
    let fade_elapsed = elapsed - HOLD_DURATION;
    if fade_elapsed >= FADE_DURATION {
        return (0., OverlayPhase::Idle);
    }
    let t = (fade_elapsed.as_secs_f32() / FADE_DURATION.as_secs_f32()).clamp(0., 1.);
    let eased = (1. - t).powi(3);
    (eased, OverlayPhase::Fading)
}

pub struct SlimScrollbar {
    id: ElementId,
    handle: Rc<dyn ScrollbarHandle>,
}

impl SlimScrollbar {
    #[track_caller]
    pub fn vertical<H: ScrollbarHandle + Clone>(handle: &H) -> Self {
        let caller = Location::caller();
        Self {
            id: ElementId::CodeLocation(*caller),
            handle: Rc::new(handle.clone()),
        }
    }
}

impl IntoElement for SlimScrollbar {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

pub struct SlimScrollbarPrepaint {
    state: ScrollbarState,
    hitbox: Hitbox,
    track_bounds: Bounds<Pixels>,
}

impl Element for SlimScrollbar {
    type RequestLayoutState = ();
    type PrepaintState = SlimScrollbarPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.position = Position::Absolute;
        style.inset = Edges::all(px(0.).into());
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let state = window.with_optional_element_state(global_id, |prev, _| {
            let s: ScrollbarState = prev.flatten().unwrap_or_default();
            (s.clone(), Some(s))
        });
        let track_bounds = Bounds::new(
            point(bounds.right() - px(TRACK_WIDTH), bounds.top()),
            size(px(TRACK_WIDTH), bounds.size.height),
        );
        let hitbox = window.insert_hitbox(track_bounds, HitboxBehavior::Normal);
        let _ = cx;
        SlimScrollbarPrepaint { state, hitbox, track_bounds }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let viewport_h = f32::from(bounds.size.height);
        let content_h = f32::from(self.handle.content_size().height);
        let offset = self.handle.offset();
        let offset_y = f32::from(offset.y);

        let now = Instant::now();
        let mut inner = prepaint.state.0.get();
        if !inner.initialized {
            inner.initialized = true;
            inner.last_offset_y = offset_y;
        } else if (offset_y - inner.last_offset_y).abs() > 0.25 {
            inner.last_offset_y = offset_y;
            inner.last_active = Some(now);
        }
        let hovered_now = prepaint.hitbox.is_hovered(window);
        if hovered_now != inner.hovered {
            inner.hovered = hovered_now;
            if hovered_now {
                inner.last_active = Some(now);
            }
        }
        prepaint.state.0.set(inner);

        let geom = thumb_geometry(viewport_h, content_h, offset_y);
        if let Some((thumb_top, thumb_h, _)) = geom {
            let (alpha, phase) = overlay_opacity(&inner, now);
            if alpha > 0.01 {
                let lit = inner.hovered || inner.dragging;
                let width = if lit { THUMB_HOVER_WIDTH } else { THUMB_WIDTH };
                let inset = if lit { RIGHT_INSET_HOVER } else { RIGHT_INSET };
                let theme = cx.theme();
                let base = if lit { theme.scrollbar_thumb_hover } else { theme.scrollbar_thumb };
                let color = base.opacity(alpha);
                let thumb_bounds = Bounds::new(
                    point(bounds.right() - px(inset + width), bounds.top() + px(thumb_top)),
                    size(px(width), px(thumb_h)),
                );
                window.paint_quad(fill(thumb_bounds, color).corner_radii(px(width / 2.)));
            }

            match phase {
                OverlayPhase::Fading => window.request_animation_frame(),
                OverlayPhase::Holding(delay) if !inner.fade_wake_scheduled => {
                    // Keep the hold period completely idle. One task follows the latest
                    // activation time, instead of each scroll queuing another redraw.
                    inner.fade_wake_scheduled = true;
                    prepaint.state.0.set(inner);

                    let weak_state = Rc::downgrade(&prepaint.state.0);
                    let current_view = window.current_view();
                    window
                        .spawn(cx, async move |cx| {
                            let mut delay = delay;

                            loop {
                                Timer::after(delay).await;

                                let Some(state) = weak_state.upgrade() else {
                                    break;
                                };
                                let mut inner = state.get();
                                match overlay_opacity(&inner, Instant::now()).1 {
                                    OverlayPhase::Holding(next_delay) => delay = next_delay,
                                    OverlayPhase::Fading | OverlayPhase::Idle => {
                                        inner.fade_wake_scheduled = false;
                                        state.set(inner);
                                        let _ = cx.update(|_, cx| cx.notify(current_view));
                                        break;
                                    }
                                }
                            }
                        })
                        .detach();
                }
                _ => {}
            }
        }

        // Mouse interactions: hover wake, thumb drag, track jump.
        let track_bounds = prepaint.track_bounds;
        let state_down = prepaint.state.clone();
        let hitbox_down = prepaint.hitbox.clone();
        let handle_down = self.handle.clone();
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || e.button != MouseButton::Left || !hitbox_down.is_hovered(window) {
                return;
            }
            let content_h = f32::from(handle_down.content_size().height);
            let cur_offset = handle_down.offset();
            let Some((thumb_top, thumb_h, max_scroll)) = thumb_geometry(viewport_h, content_h, f32::from(cur_offset.y)) else {
                return;
            };
            cx.stop_propagation();
            let y = f32::from(e.position.y - bounds.top());
            let grab = if (thumb_top..=thumb_top + thumb_h).contains(&y) {
                y - thumb_top
            } else {
                let track_h = (viewport_h - EDGE_MARGIN * 2.).max(1.);
                let room = (track_h - thumb_h).max(1.);
                let target_top = (y - thumb_h / 2. - EDGE_MARGIN).clamp(0., room);
                let next_scroll = (target_top / room) * max_scroll;
                handle_down.set_offset(point(cur_offset.x, px(-next_scroll)));
                thumb_h / 2.
            };
            handle_down.start_drag();
            let mut inner = state_down.0.get();
            inner.dragging = true;
            inner.drag_grab_y = grab;
            inner.last_active = Some(Instant::now());
            state_down.0.set(inner);
            window.refresh();
        });

        let state_move = prepaint.state.clone();
        let handle_move = self.handle.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, _| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let mut inner = state_move.0.get();
            if inner.dragging {
                let content_h = f32::from(handle_move.content_size().height);
                let cur_offset = handle_move.offset();
                if let Some((_, thumb_h, max_scroll)) = thumb_geometry(viewport_h, content_h, f32::from(cur_offset.y)) {
                    let track_h = (viewport_h - EDGE_MARGIN * 2.).max(1.);
                    let room = (track_h - thumb_h).max(1.);
                    let y = f32::from(e.position.y - bounds.top());
                    let target_top = (y - inner.drag_grab_y - EDGE_MARGIN).clamp(0., room);
                    let next_scroll = (target_top / room) * max_scroll;
                    handle_move.set_offset(point(cur_offset.x, px(-next_scroll)));
                    inner.last_offset_y = -next_scroll;
                    inner.last_active = Some(Instant::now());
                    state_move.0.set(inner);
                    window.refresh();
                }
                return;
            }
            let over = track_bounds.contains(&e.position);
            if over != inner.hovered {
                inner.hovered = over;
                inner.last_active = Some(Instant::now());
                state_move.0.set(inner);
                window.refresh();
            }
        });

        let state_up = prepaint.state.clone();
        let handle_up = self.handle.clone();
        window.on_mouse_event(move |_: &MouseUpEvent, phase, window, _| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let mut inner = state_up.0.get();
            if inner.dragging {
                inner.dragging = false;
                inner.last_active = Some(Instant::now());
                state_up.0.set(inner);
                handle_up.end_drag();
                window.refresh();
            }
        });
    }
}

/// Extension trait mirroring `gpui_component::scroll::ScrollableElement`, using
/// Chat's slim native overlay scrollbar.
pub trait SlimScrollableElement: ParentElement + Sized {
    #[track_caller]
    fn slim_vertical_scrollbar<H: ScrollbarHandle + Clone>(self, scroll_handle: &H) -> Self {
        self.child(SlimScrollbar::vertical(scroll_handle))
    }
}

impl<T: ParentElement> SlimScrollableElement for T {}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn thumb_geometry_respects_min_size_and_scroll_bounds() {
        assert!(thumb_geometry(200., 180., 0.).is_none());
        let (top0, h0, max0) = thumb_geometry(200., 1000., 0.).unwrap();
        assert_eq!(max0, 800.);
        assert!((top0 - EDGE_MARGIN).abs() < 0.01);
        assert!(h0 >= MIN_THUMB);

        let (top_end, h_end, _) = thumb_geometry(200., 1000., -800.).unwrap();
        assert!((top_end + h_end - (200. - EDGE_MARGIN)).abs() < 0.01);
    }

    #[::core::prelude::v1::test]
    fn overlay_fades_out_after_hold_window() {
        let t0 = Instant::now();
        let state = ScrollbarInner { last_active: Some(t0), ..Default::default() };
        let (a_hold, hold_phase) = overlay_opacity(&state, t0 + Duration::from_millis(200));
        assert_eq!(a_hold, 1.);
        assert_eq!(
            hold_phase,
            OverlayPhase::Holding(Duration::from_millis(450))
        );

        let (a_mid, fade_phase) =
            overlay_opacity(&state, t0 + HOLD_DURATION + Duration::from_millis(140));
        assert!(a_mid > 0. && a_mid < 1.);
        assert_eq!(fade_phase, OverlayPhase::Fading);

        let (a_done, done_phase) = overlay_opacity(
            &state,
            t0 + HOLD_DURATION + FADE_DURATION + Duration::from_millis(10),
        );
        // A late delayed wake must repaint this settled state once to clear the thumb.
        assert_eq!(a_done, 0.);
        assert_eq!(done_phase, OverlayPhase::Idle);
    }

    #[::core::prelude::v1::test]
    fn reactivation_during_hold_defers_the_fade_wake() {
        let t0 = Instant::now();
        let mut state = ScrollbarInner {
            last_active: Some(t0),
            ..Default::default()
        };

        let (_, first_hold) = overlay_opacity(&state, t0 + Duration::from_millis(200));
        assert_eq!(
            first_hold,
            OverlayPhase::Holding(Duration::from_millis(450))
        );

        // A second scroll during the existing hold extends the opaque period.
        state.last_active = Some(t0 + Duration::from_millis(300));
        let (_, reactivated_hold) = overlay_opacity(&state, t0 + Duration::from_millis(650));
        assert_eq!(
            reactivated_hold,
            OverlayPhase::Holding(Duration::from_millis(300))
        );

        let (_, fade_phase) = overlay_opacity(&state, t0 + Duration::from_millis(951));
        assert_eq!(fade_phase, OverlayPhase::Fading);
    }
}
