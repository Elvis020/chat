//! Small compatibility wrapper around GPUI's virtual chat list.
//!
//! Keeping this surface deliberately close to `ScrollHandle` lets the find,
//! selection and prompt-rail code retain pixel-oriented behavior while the
//! transcript itself is laid out as variable-height virtual rows.
use gpui::{Bounds, ListAlignment, ListOffset, ListState, Pixels, Point, Size, point, px};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub(super) struct TranscriptRenderProbe {
    pub total_rows: usize,
    pub built_rows: Vec<usize>,
    pub built_block_ids: Vec<usize>,
    pub logical_markdown_parses: usize,
    pub peak_rich_rows_built: usize,
}

#[derive(Clone, Debug)]
pub(super) struct TranscriptScroll {
    state: RefCell<ListState>,
    rows: Cell<usize>,
    thread: Cell<Option<usize>>,
    measured_geometry: Cell<Option<(Pixels, Pixels)>>,
    initial_measurement_rows: Rc<Cell<usize>>,
}

impl TranscriptScroll {
    pub(super) fn new() -> Self {
        Self {
            state: RefCell::new(ListState::new(0, ListAlignment::Top, px(320.)).measure_all()),
            rows: Cell::new(0),
            thread: Cell::new(None),
            measured_geometry: Cell::new(None),
            initial_measurement_rows: Rc::new(Cell::new(0)),
        }
    }

    pub(super) fn state(&self) -> ListState {
        self.state.borrow().clone()
    }

    /// `measure_all` asks for every row before it immediately asks for the
    /// viewport rows in the same prepaint pass. Supply inexpensive estimates
    /// for precisely that first ordered run, then render real rows straight
    /// away for the viewport.
    pub(super) fn initial_measurement_rows(&self) -> Rc<Cell<usize>> {
        self.initial_measurement_rows.clone()
    }

    /// Start a different thread with fresh measurements. A same-thread append
    /// keeps already measured rows and therefore preserves the reading anchor.
    pub(super) fn sync_thread(&self, thread: usize, rows: usize) -> bool {
        if self.thread.replace(Some(thread)) != Some(thread) {
            self.reset_and_measure(rows);
            true
        } else {
            false
        }
    }

    pub(super) fn sync_rows(&self, rows: usize, changed: std::ops::Range<usize>) {
        let old_rows = self.rows.get();
        if rows != old_rows {
            let removed = changed.end.saturating_sub(changed.start);
            let retained = old_rows.saturating_sub(removed);
            self.state
                .borrow()
                .splice(changed, rows.saturating_sub(retained));
            self.rows.set(rows);
        } else if changed.start != changed.end {
            self.state
                .borrow()
                .splice(changed.clone(), changed.end - changed.start);
        }
    }

    pub(super) fn reset_and_measure(&self, rows: usize) {
        let anchor = self.state().logical_scroll_top();
        *self.state.borrow_mut() = ListState::new(rows, ListAlignment::Top, px(320.)).measure_all();
        self.rows.set(rows);
        self.initial_measurement_rows.set(rows);
        self.state().scroll_to(anchor);
    }

    /// Width changes invalidate GPUI's cached row heights. Re-measure once and
    /// retain the logical row/offset so a reader does not jump to the top.
    pub(super) fn remeasure_for_geometry(&self, width: Pixels, text_size: Pixels) {
        if width == px(0.) {
            return;
        }

        let geometry = (width, text_size);
        // A thread reset already created a fresh `measure_all` list. The first
        // nonzero width merely records that baseline; resetting here would
        // discard its initialized estimate run before GPUI can consume it.
        let Some(previous_geometry) = self.measured_geometry.replace(Some(geometry)) else {
            return;
        };
        if previous_geometry == geometry {
            return;
        }

        let anchor = self.state().logical_scroll_top();
        self.reset_and_measure(self.rows.get());
        self.state().scroll_to(anchor);
    }

    pub(super) fn scroll_to_bottom(&self) {
        self.state().scroll_to(ListOffset {
            item_ix: self.rows.get(),
            offset_in_item: px(0.),
        });
    }

    pub(super) fn bounds(&self) -> Bounds<Pixels> {
        self.state().viewport_bounds()
    }

    pub(super) fn offset(&self) -> Point<Pixels> {
        self.state().scroll_px_offset_for_scrollbar()
    }

    pub(super) fn max_offset(&self) -> Size<Pixels> {
        self.state().max_offset_for_scrollbar()
    }

    pub(super) fn set_offset(&self, offset: Point<Pixels>) {
        self.state()
            .set_offset_from_scrollbar(point(px(0.), offset.y));
    }

    pub(super) fn reveal_row(&self, row: usize) {
        self.state().scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: px(0.),
        });
    }

    pub(super) fn first_visible_row(&self) -> usize {
        self.state().logical_scroll_top().item_ix
    }
}
