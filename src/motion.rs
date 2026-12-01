//! Layout-stable surface motion for overlays and panels.
//!
//! GPUI lays out an element before it prepaints its hitboxes.  This wrapper
//! deliberately leaves layout alone, then moves the prepaint pass so the
//! visual position and hitboxes travel together.
use gpui::{
    AnyElement, App, Bounds, Corner, Element, ElementId, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, ParentElement, Pixels, Point, Styled, Window, div, point, px,
};
use std::time::{Duration, Instant};

/// The small set of entrance directions shared by transient UI surfaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Dialog,
    Fade,
    LeftPanel,
    RightPanel,
    Popover,
    PopoverAbove,
    SubmenuRight,
    SubmenuLeft,
    Accordion,
    Instant,
}

/// Evaluate a CSS-style cubic-bezier(x1, y1, x2, y2) at normalized time `t` in 0..=1.
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    if t <= 0. || t >= 1. {
        return t;
    }
    let sample_x = |u: f32| -> f32 {
        let inv = 1. - u;
        3. * inv * inv * u * x1 + 3. * inv * u * u * x2 + u * u * u
    };
    let sample_dx = |u: f32| -> f32 {
        let inv = 1. - u;
        3. * inv * inv * x1 + 6. * inv * u * (x2 - x1) + 3. * u * u * (1. - x2)
    };
    let sample_y = |u: f32| -> f32 {
        let inv = 1. - u;
        3. * inv * inv * u * y1 + 3. * inv * u * u * y2 + u * u * u
    };

    // Newton-Raphson with bisection fallback for guaranteed monotonic convergence.
    let (mut lo, mut hi, mut u) = (0.0_f32, 1.0_f32, t);
    for _ in 0..6 {
        let err = sample_x(u) - t;
        if err.abs() < 1e-5 {
            return sample_y(u);
        }
        if err < 0. {
            lo = u;
        } else {
            hi = u;
        }
        let dx = sample_dx(u);
        if dx.abs() > 1e-6 {
            let next = u - err / dx;
            if next > lo && next < hi {
                u = next;
                continue;
            }
        }
        u = 0.5 * (lo + hi);
    }
    sample_y(u)
}

/// Smooth ease-out `(0.16, 1, 0.3, 1)` for panels, modals, and accordions.
pub fn ease_out(t: f32) -> f32 {
    cubic_bezier(0.16, 1.0, 0.3, 1.0, t)
}

/// Strong ease-out `(0.23, 1, 0.32, 1)` for popovers, menus, and tooltips.
pub fn ease_out_snappy(t: f32) -> f32 {
    cubic_bezier(0.23, 1.0, 0.32, 1.0, t)
}

impl Surface {
    /// Picks the correct vertical entrance for an anchored popover.
    pub fn popover(corner: Corner) -> Self {
        match corner {
            Corner::TopLeft | Corner::TopRight => Self::Popover,
            Corner::BottomLeft | Corner::BottomRight => Self::PopoverAbove,
        }
    }

    /// Picks the horizontal entrance for a nested menu.
    pub fn submenu(opens_right: bool) -> Self {
        if opens_right {
            Self::SubmenuRight
        } else {
            Self::SubmenuLeft
        }
    }

    fn offset(self, progress: f32) -> Point<Pixels> {
        let remaining = 1. - progress;
        match self {
            Self::Dialog => point(px(0.), px(20. * remaining)),
            Self::Fade => Point::default(),
            Self::LeftPanel => point(px(-24. * remaining), px(0.)),
            Self::RightPanel => point(px(24. * remaining), px(0.)),
            Self::Popover => point(px(0.), px(-5. * remaining)),
            Self::PopoverAbove => point(px(0.), px(5. * remaining)),
            Self::SubmenuRight => point(px(-4. * remaining), px(0.)),
            Self::SubmenuLeft => point(px(4. * remaining), px(0.)),
            Self::Accordion => point(px(0.), px(-8. * remaining)),
            Self::Instant => Point::default(),
        }
    }

    fn ease(self, t: f32) -> f32 {
        match self {
            Self::Popover | Self::PopoverAbove | Self::SubmenuRight | Self::SubmenuLeft => {
                ease_out_snappy(t)
            }
            _ => ease_out(t),
        }
    }

    pub fn duration(self, opening: bool) -> Duration {
        match (self, opening) {
            (Self::Instant, _) => Duration::ZERO,
            (Self::Dialog, true) => Duration::from_millis(260),
            (Self::Dialog, false) => Duration::from_millis(180),
            (Self::Fade, true) => Duration::from_millis(240),
            (Self::Fade, false) => Duration::from_millis(160),
            (Self::LeftPanel | Self::RightPanel, true) => Duration::from_millis(280),
            (Self::LeftPanel | Self::RightPanel, false) => Duration::from_millis(200),
            (Self::Popover | Self::PopoverAbove, true) => Duration::from_millis(210),
            (Self::Popover | Self::PopoverAbove, false) => Duration::from_millis(150),
            (Self::SubmenuRight | Self::SubmenuLeft, true) => Duration::from_millis(190),
            (Self::SubmenuRight | Self::SubmenuLeft, false) => Duration::from_millis(140),
            (Self::Accordion, true) => Duration::from_millis(240),
            (Self::Accordion, false) => Duration::from_millis(160),
        }
    }
}

/// Whether the operating system has asked for motion to be reduced.
///
/// `CHAT_REDUCE_MOTION=1` is useful in automated checks and on platforms where
/// GPUI does not currently expose the platform accessibility preference.
pub fn reduced() -> bool {
    if std::env::var_os("CHAT_REDUCE_MOTION").is_some_and(|value| value != "0") {
        return true;
    }

    system_reduced()
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
fn system_reduced() -> bool {
    use objc::{class, msg_send, sel, sel_impl};

    // NSWorkspace is the public AppKit source for this accessibility setting.
    unsafe {
        let workspace: *mut objc::runtime::Object = msg_send![class!(NSWorkspace), sharedWorkspace];
        let reduced: bool = msg_send![workspace, accessibilityDisplayShouldReduceMotion];
        reduced
    }
}

#[cfg(not(target_os = "macos"))]
fn system_reduced() -> bool {
    false
}

#[derive(Clone, Copy, Debug)]
struct Transition {
    target: bool,
    from: f32,
    started: Instant,
}

impl Transition {
    fn new(target: bool, now: Instant) -> Self {
        Self {
            target,
            from: (!target) as u8 as f32,
            started: now,
        }
    }

    fn sample(self, surface: Surface, now: Instant, reduce: bool) -> f32 {
        if reduce {
            return self.target as u8 as f32;
        }

        let duration = surface.duration(self.target);
        if duration.is_zero() {
            return self.target as u8 as f32;
        }
        let elapsed = (now - self.started).as_secs_f32() / duration.as_secs_f32();
        let t = elapsed.clamp(0., 1.);
        let eased = surface.ease(t);
        self.from + ((self.target as u8 as f32) - self.from) * eased
    }

    fn running(self, surface: Surface, now: Instant, reduce: bool) -> bool {
        !reduce
            && !surface.duration(self.target).is_zero()
            && now - self.started < surface.duration(self.target)
    }
}

/// Adds an opacity and visual-position transition without animating geometry.
///
/// Keep the wrapper in the tree while `visible` is false if an exit animation
/// is desired. The state samples its in-flight position before reversing, so a
/// pointer toggle never jumps through its resting position.
pub fn entrance<E>(
    id: impl Into<ElementId>,
    visible: bool,
    surface: Surface,
    child: E,
) -> Entrance<E>
where
    E: IntoElement + 'static,
{
    Entrance {
        id: id.into(),
        visible,
        surface,
        fill: false,
        started_at: None,
        child: Some(child),
    }
}

/// The full-size form of [`entrance`], for a surface inside a fixed panel.
pub fn entrance_fill<E>(
    id: impl Into<ElementId>,
    visible: bool,
    surface: Surface,
    child: E,
) -> Entrance<E>
where
    E: IntoElement + 'static,
{
    Entrance {
        id: id.into(),
        visible,
        surface,
        fill: true,
        started_at: None,
        child: Some(child),
    }
}

/// Moves a subtree visually (and moves its hitboxes with it) without changing
/// the layout allocated to it. Callers provide their own sampled offset.
pub fn visual_offset<E>(offset: Point<Pixels>, child: E) -> VisualOffset<E>
where
    E: IntoElement + 'static,
{
    VisualOffset {
        offset,
        child: Some(child),
    }
}

pub struct VisualOffset<E> {
    offset: Point<Pixels>,
    child: Option<E>,
}

impl<E: IntoElement + 'static> IntoElement for VisualOffset<E> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl<E: IntoElement + 'static> Element for VisualOffset<E> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child = self
            .child
            .take()
            .expect("visual offset is laid out once")
            .into_any_element();
        let layout = child.request_layout(window, cx);
        (layout, child)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_element_offset(self.offset, |window| child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
    }
}

pub struct Entrance<E> {
    id: ElementId,
    visible: bool,
    surface: Surface,
    fill: bool,
    started_at: Option<Instant>,
    child: Option<E>,
}

impl<E> Entrance<E> {
    /// Continue an entrance from the original user action after a remount.
    pub fn started_at(mut self, started_at: Instant) -> Self {
        self.started_at = Some(started_at);
        self
    }
}

impl<E: IntoElement + 'static> IntoElement for Entrance<E> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl<E: IntoElement + 'static> Element for Entrance<E> {
    type RequestLayoutState = (AnyElement, f32);
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let global_id = global_id.expect("motion entrances always have an id");
        let visible = self.visible;
        let surface = self.surface;
        let now = Instant::now();
        let started_at = self.started_at.unwrap_or(now);
        let reduce = reduced();

        window.with_element_state(global_id, |state: Option<Transition>, window| {
            let mut state = state.unwrap_or_else(|| Transition::new(visible, started_at));
            let progress = state.sample(surface, now, reduce);
            if state.target != visible {
                state = Transition {
                    target: visible,
                    from: progress,
                    started: now,
                };
            }
            let progress = state.sample(surface, now, reduce);
            if state.running(surface, now, reduce) {
                window.request_animation_frame();
            }

            let mut wrapper = div().opacity(progress);
            if self.fill {
                wrapper = wrapper.size_full();
            }
            let mut child = wrapper
                .child(self.child.take().expect("motion entrance is laid out once"))
                .into_any_element();
            let layout = child.request_layout(window, cx);
            ((layout, (child, progress)), state)
        })
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let offset = self.surface.offset(state.1);
        window.with_element_offset(offset, |window| state.0.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        state.0.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transition_reverses_from_its_sampled_position() {
        let start = Instant::now();
        let opening = Transition::new(true, start);
        let halfway = start + Duration::from_millis(110);
        let from = opening.sample(Surface::Dialog, halfway, false);
        let closing = Transition {
            target: false,
            from,
            started: halfway,
        };
        let after_reverse = closing.sample(Surface::Dialog, halfway, false);

        assert!((from - after_reverse).abs() < f32::EPSILON);
        assert!(
            closing.sample(
                Surface::Dialog,
                halfway + Surface::Dialog.duration(false),
                false
            ) < 0.001
        );
    }

    #[test]
    fn reduced_motion_is_immediate() {
        let now = Instant::now();
        assert_eq!(
            Transition::new(true, now).sample(Surface::Dialog, now, true),
            1.
        );
        assert_eq!(
            Transition::new(false, now).sample(Surface::Dialog, now, true),
            0.
        );
    }

    #[test]
    fn remount_uses_the_original_action_start() {
        let action = Instant::now();
        let total = Surface::Popover.duration(true);
        let remount = action + total - Duration::from_millis(1);
        let original = Transition::new(true, action).sample(Surface::Popover, remount, false);
        let resumed = Transition::new(true, action).sample(Surface::Popover, remount, false);
        let replayed = Transition::new(true, remount).sample(Surface::Popover, remount, false);

        assert!(original > 0.999, "the original entrance is almost complete");
        assert!((original - resumed).abs() < f32::EPSILON);
        assert!(
            replayed < 0.001,
            "a remount must not restart from invisible"
        );
        assert_eq!(
            Transition::new(true, action).sample(
                Surface::Popover,
                action + total,
                false
            ),
            1.
        );
    }

    #[test]
    fn popovers_enter_from_their_anchor_edge() {
        assert!(Surface::popover(Corner::TopLeft).offset(0.).y < px(0.));
        assert!(Surface::popover(Corner::BottomRight).offset(0.).y > px(0.));
        assert!(Surface::submenu(true).offset(0.).x < px(0.));
        assert!(Surface::submenu(false).offset(0.).x > px(0.));
    }
}
