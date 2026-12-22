// Adapted from Monocode composer_motion.rs (MIT)
//! Move the first submitted composer's painted surface from its empty-thread
//! slot to the bottom dock without moving the transcript layout.

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, Point, Window, point, px,
};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

const LAUNCH_WINDOW: Duration = Duration::from_millis(1500);

struct Launch {
    from: Bounds<Pixels>,
    captured: Instant,
    animation: Option<(crate::motion::Spring, Point<Pixels>)>,
}

#[derive(Clone, Default)]
pub(crate) struct ComposerMotion(Rc<RefCell<Option<Launch>>>);

impl ComposerMotion {
    pub(crate) fn capture(&self, from: Option<Bounds<Pixels>>) {
        *self.0.borrow_mut() = from.map(|from| Launch {
            from,
            captured: Instant::now(),
            animation: None,
        });
    }

    pub(crate) fn wrap(&self, child: impl IntoElement) -> impl IntoElement {
        Slide {
            motion: self.clone(),
            child: child.into_any_element(),
        }
    }

    pub(crate) fn offset(
        &self,
        to: Bounds<Pixels>,
        now: Instant,
        reduced: bool,
    ) -> (Point<Pixels>, bool) {
        let mut state = self.0.borrow_mut();
        let Some(launch) = state.as_mut() else {
            return (Point::default(), false);
        };
        if reduced
            || (launch.animation.is_none()
                && now.saturating_duration_since(launch.captured) > LAUNCH_WINDOW)
        {
            *state = None;
            return (Point::default(), false);
        }
        if launch.animation.is_none()
            && (to.top() - launch.from.top() <= px(1.)
                || launch.from.bottom() >= to.bottom() - px(1.))
        {
            *state = None;
            return (Point::default(), false);
        }
        let (spring, delta) = launch.animation.get_or_insert_with(|| {
            (
                crate::motion::Spring::new(0.0, 1.0, now),
                point(
                    launch.from.center().x - to.center().x,
                    launch.from.top() - to.top(),
                ),
            )
        });
        let delta = *delta;
        if delta.x.abs() < px(1.) && delta.y.abs() < px(1.) {
            *state = None;
            return (Point::default(), false);
        }
        let (progress, active) = spring.step(crate::motion::SpringConfig::composer(), now, false);
        if !active {
            *state = None;
            return (Point::default(), false);
        }
        let remaining = (1. - progress).max(0.0);
        (delta * remaining, true)
    }
}

struct Slide {
    motion: ComposerMotion,
    child: AnyElement,
}

impl IntoElement for Slide {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Slide {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let reduced = crate::motion::reduced() || cfg!(test);
        let (offset, active) = self.motion.offset(bounds, Instant::now(), reduced);
        if active {
            window.request_animation_frame();
        }
        // Prepaint moves paint bounds, hitboxes, the caret, and IME together.
        window.with_element_offset(offset, |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    #[test]
    fn launch_glides_with_easing_then_settles() {
        let motion = ComposerMotion::default();
        let from = Bounds::new(point(px(100.), px(300.)), size(px(600.), px(150.)));
        let to = Bounds::new(point(px(50.), px(700.)), size(px(700.), px(100.)));
        motion.capture(Some(from));
        let start = Instant::now();
        assert_eq!(
            motion.offset(to, start, false),
            (point(px(0.), px(-400.)), true)
        );
        // Step 24 frames at 120 Hz (~200 ms): composer glides smoothly toward dock.
        let mut t = start;
        let mut middle = Point::default();
        let mut active = true;
        for _ in 0..24 {
            t += Duration::from_micros(8333);
            (middle, active) = motion.offset(to, t, false);
        }
        assert!(active && middle.y > px(-220.) && middle.y < px(0.));
        // Continues stepping until the spring settles completely.
        for _ in 0..100 {
            t += Duration::from_micros(8333);
            (middle, active) = motion.offset(to, t, false);
            if !active {
                break;
            }
        }
        assert_eq!((middle, active), (Point::default(), false));
    }

    #[test]
    fn reduced_motion_stale_and_unmoved_launches_settle_immediately() {
        let motion = ComposerMotion::default();
        let from = Bounds::new(point(px(0.), px(300.)), size(px(600.), px(100.)));
        let to = Bounds::new(point(px(0.), px(700.)), from.size);
        assert!(!motion.offset(to, Instant::now(), false).1);
        motion.capture(Some(from));
        assert!(!motion.offset(to, Instant::now(), true).1);
        motion.capture(Some(from));
        assert!(
            !motion
                .offset(
                    to,
                    Instant::now() + LAUNCH_WINDOW + Duration::from_millis(1),
                    false
                )
                .1
        );
        motion.capture(Some(to));
        assert!(!motion.offset(to, Instant::now(), false).1);
        // Upward move or already-docked multiline draft clearing snaps instead of hopping.
        let lower = Bounds::new(point(px(0.), px(750.)), size(px(600.), px(100.)));
        motion.capture(Some(lower));
        assert!(!motion.offset(to, Instant::now(), false).1);
        let docked_tall = Bounds::new(point(px(0.), px(620.)), size(px(600.), px(180.)));
        let docked_short = Bounds::new(point(px(0.), px(700.)), size(px(600.), px(100.)));
        motion.capture(Some(docked_tall));
        assert!(!motion.offset(docked_short, Instant::now(), false).1);
    }
}
