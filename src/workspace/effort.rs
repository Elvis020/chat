//! Reasoning effort as a tactile segmented track: the agent's levels are stops
//! along a horizontal rail, from least to most. The popover opens above the
//! composer's effort badge.
use super::ui::*;
use super::*;
use crate::agent::Choice;
use crate::icons::Glyph;
use gpui_component::{IconName, tooltip::Tooltip};

/// Horizontal inset for drag-to-scrub hit-testing along the segmented track.
const TRACK_INSET: f32 = 12.;

/// A calm one-line speed/thoroughness description for an effort choice.
fn effort_description(choice: &Choice) -> String {
    if let Some(detail) = choice.detail.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        return detail.to_string();
    }
    let key = choice.id.to_ascii_lowercase();
    let name = choice.name.to_ascii_lowercase();
    if key.contains("low") || name == "low" || key.contains("min") || key.contains("fast") {
        "Fastest responses, light reasoning".to_string()
    } else if key.contains("med") || name == "medium" || key.contains("bal") {
        "Balanced speed and depth".to_string()
    } else if key.contains("max") || key.contains("xhigh") || name == "max" {
        "Maximum depth, slowest responses".to_string()
    } else if key.contains("high") || name == "high" {
        "Thorough reasoning for complex tasks".to_string()
    } else {
        format!("{} reasoning effort", choice.name)
    }
}

impl Workspace {
    /// The stop under the pointer, from where the track was last painted.
    fn effort_step(&self, x: Pixels, steps: usize) -> usize {
        if steps <= 1 {
            return 0;
        }
        let track = self.effort_track.get();
        let span = (track.size.width - px(TRACK_INSET * 2.)).max(px(1.));
        let share = ((x - track.left() - px(TRACK_INSET)) / span).clamp(0., 1.);
        (share * (steps - 1) as f32).round() as usize
    }

    /// Move to the stop under `x`, if it isn't already there.
    fn slide_effort(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(setting) = self.setting(Role::Effort).cloned() else {
            return;
        };
        if setting.choices.len() < 2 {
            return;
        }
        let step = self.effort_step(x, setting.choices.len());
        let choice = &setting.choices[step];
        if choice.id != setting.current {
            self.set_setting(setting.id.clone(), choice.id.clone(), cx);
        }
    }

    pub(super) fn close_effort(&mut self, cx: &mut Context<Self>) {
        if self.effort_open {
            self.effort_open = false;
            self.effort_motion = None;
            self.effort_dragging = false;
            cx.notify();
        }
    }

    pub(super) fn effort_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = palette(cx);
        let thread = self.current_thread()?;
        let setting = self.setting(Role::Effort)?;
        let at = setting
            .choices
            .iter()
            .position(|c| c.id == setting.current)
            .unwrap_or(0);
        let active_choice = setting.choices.get(at);
        let description = active_choice
            .map(effort_description)
            .unwrap_or_else(|| "Adjust reasoning depth".to_string());
        let model = self.setting(Role::Model).map(|m| m.current_name().to_string());
        // What the agent started the session on, to go back to.
        let default = thread
            .defaults
            .iter()
            .find(|(id, _)| *id == setting.id)
            .map(|(_, v)| v.clone());
        let can_reset = default.as_ref().is_some_and(|d| *d != setting.current);

        let track = self.effort_track.clone();
        let setting_id = setting.id.clone();

        let mut rail = row()
            .id("effort-track")
            .relative()
            .w_full()
            .h(px(30.))
            .p(px(3.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(rgb(colors.hover))
            .border_1()
            .border_color(rgb(colors.row_border))
            .cursor_pointer()
            .child(
                canvas(
                    move |bounds, window, _| {
                        if track.get() != bounds {
                            track.set(bounds);
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );

        for (i, choice) in setting.choices.iter().enumerate() {
            let active = i == at;
            let choice_id = choice.id.clone();
            let id = setting_id.clone();
            rail = rail.child(
                row()
                    .id(("effort-stop", i))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(px(6.))
                    .justify_center()
                    .rounded(px(6.))
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .cursor_pointer()
                    .when(active, |s| {
                        s.bg(rgb(colors.panel))
                            .border_1()
                            .border_color(rgb(colors.border))
                            .shadow_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text))
                    })
                    .when(!active, |s| {
                        s.text_color(rgb(colors.muted))
                            .hover(|s| s.text_color(rgb(colors.text)))
                            .active(|s| s.opacity(0.8))
                    })
                    .child(div().truncate().child(choice.name.clone()))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if !s.effort_dragging {
                            s.set_setting(id.clone(), choice_id.clone(), cx);
                        }
                    })),
            );
        }

        rail = rail
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, e: &MouseDownEvent, _, cx| {
                    s.effort_dragging = true;
                    s.slide_effort(e.position.x, cx);
                }),
            )
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                if s.effort_dragging && e.pressed_button == Some(MouseButton::Left) {
                    s.slide_effort(e.position.x, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _, _, _| s.effort_dragging = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|s, _, _, _| s.effort_dragging = false),
            );

        let reset = {
            let (id, default) = (setting.id.clone(), default.clone());
            row()
                .id("effort-reset")
                .size(px(20.))
                .justify_center()
                .rounded(px(5.))
                .text_color(rgb(if can_reset { colors.muted } else { colors.quiet }))
                .when(can_reset, |s| {
                    s.cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                        .tooltip(|w, cx| Tooltip::new("Back to the default").build(w, cx))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(default) = &default {
                                s.set_setting(id.clone(), default.clone(), cx);
                            }
                        }))
                })
                .child(icon(Glyph::RotateCcw).size(px(12.)))
        };

        let model_line = model.map(|name| {
            row()
                .id("effort-model")
                .gap(px(2.))
                .px_1()
                .rounded(px(4.))
                .text_size(px(crate::theme::scaled_ui(11.)))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(colors.text)))
                .child(name)
                .child(icon(IconName::ChevronRight).size(px(11.)))
                // The model is the other half of how hard the agent thinks.
                .on_click(cx.listener(|s, e: &ClickEvent, window, cx| {
                    s.close_effort(cx);
                    let weak = cx.weak_entity();
                    let build: crate::menu::Builder = Rc::new(move |cx: &App| {
                        weak.upgrade()
                            .and_then(|w| {
                                w.read(cx)
                                    .setting(Role::Model)
                                    .map(|m| chat::choices(m, weak.clone(), false))
                            })
                            .unwrap_or_default()
                    });
                    s.open_popover(
                        !e.is_keyboard(),
                        "model",
                        Point::default(),
                        Corner::BottomRight,
                        300.,
                        None,
                        build,
                        window,
                        cx,
                    );
                }))
        });

        let popover_width = (setting.choices.len() as f32 * 52. + 24.).clamp(284., 368.);
        let card = col()
            .id("effort-popover")
            .occlude()
            .w(px(popover_width))
            .px_3()
            .pt(px(10.))
            .pb(px(10.))
            .gap(px(8.))
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(10.))
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|s, _, _, cx| {
                if s.effort_open {
                    s.dismissed = Some(("effort", Instant::now()));
                    s.close_effort(cx);
                }
            }))
            .child(
                row()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        row()
                            .size(px(20.))
                            .justify_center()
                            .text_color(rgb(colors.quiet))
                            .child(icon(Glyph::Gauge).size(px(12.))),
                    )
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text))
                                    .child("Reasoning effort"),
                            )
                            .children(model_line),
                    )
                    .child(reset),
            )
            .child(rail)
            .child(
                div()
                    .px(px(2.))
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .line_height(px(crate::theme::scaled_ui(15.)))
                    .text_color(rgb(colors.muted))
                    .child(description),
            );

        Some(crate::motion::pop_in("effort-popover-anim", card).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::effort_description;
    use crate::agent::Choice;

    fn choice(id: &str, name: &str, detail: Option<&str>) -> Choice {
        Choice {
            id: id.into(),
            name: name.into(),
            detail: detail.map(Into::into),
        }
    }

    #[test]
    fn effort_descriptions_prefer_detail_or_level_defaults() {
        assert_eq!(
            effort_description(&choice("low", "Low", None)),
            "Fastest responses, light reasoning"
        );
        assert_eq!(
            effort_description(&choice("medium", "Medium", None)),
            "Balanced speed and depth"
        );
        assert_eq!(
            effort_description(&choice("high", "High", None)),
            "Thorough reasoning for complex tasks"
        );
        assert_eq!(
            effort_description(&choice("max", "Max", None)),
            "Maximum depth, slowest responses"
        );
        assert_eq!(
            effort_description(&choice("custom", "Custom", Some("Provider detail"))),
            "Provider detail"
        );
    }
}
