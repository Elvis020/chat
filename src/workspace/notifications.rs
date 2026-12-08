//! Smart-focus notification dispatch and stacked in-app toast cards for threads
//! that finish, fail, or need user attention while out of view.
use super::ui::*;
use super::*;
use crate::settings::NotificationKind;
use gpui_component::IconName;

/// Maximum number of concurrent in-app toast cards rendered in the corner stack.
pub(super) const MAX_TOASTS: usize = 3;
/// Auto-dismiss window for transient completion and error toasts; attention
/// requests stay pinned until opened, answered, or explicitly dismissed.
pub(super) const TOAST_AUTO_DISMISS: Duration = Duration::from_secs(6);

#[derive(Clone, Debug)]
pub(super) struct InAppToast {
    pub seq: u64,
    pub thread_id: usize,
    pub kind: NotificationKind,
    pub title: SharedString,
    pub project: SharedString,
    pub body: SharedString,
}

impl Workspace {
    /// Whether the chat transcript pane is currently visible in the main area
    /// (either as the active tab or in the side-by-side split).
    pub(super) fn chat_pane_visible(&self) -> bool {
        !self.dashboard_open()
            && !self.prefs_open
            && (self
                .tabs
                .get(self.active)
                .is_some_and(|t| t.kind == TabKind::Chat)
                || self.split_tab.as_ref() == Some(&TabKind::Chat))
    }

    /// Whether `thread_id` is actively on screen in front of the user right now.
    pub(super) fn is_thread_seen(&self, thread_id: usize) -> bool {
        self.window_active
            && self.chat_pane_visible()
            && self.current_thread().is_some_and(|t| t.id == thread_id)
    }

    #[cfg(test)]
    pub(super) fn has_toast_for(&self, thread_id: usize) -> bool {
        self.toasts.iter().any(|t| t.thread_id == thread_id)
    }

    pub(super) fn dismiss_toast_silent(&mut self, thread_id: usize) -> bool {
        let before = self.toasts.len();
        self.toasts.retain(|t| t.thread_id != thread_id);
        self.toasts.len() != before
    }

    pub(super) fn dismiss_toast(&mut self, thread_id: usize, cx: &mut Context<Self>) {
        if self.dismiss_toast_silent(thread_id) {
            cx.notify();
        }
    }

    /// Clear OS banner and in-app toast once a waiting thread's permission or
    /// question has been answered (from Mac or paired iPhone), or when deleted.
    pub(super) fn clear_thread_attention(&mut self, thread_id: usize) {
        crate::notify::withdraw(thread_id);
        self.dismiss_toast_silent(thread_id);
    }

    /// Whenever the current thread's chat view is genuinely visible in an active
    /// window, clear its unread badge, OS notification, and any lingering toast.
    pub(super) fn reconcile_visible_thread_seen(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.current_thread().map(|t| t.id) else {
            return;
        };
        if !self.is_thread_seen(id) {
            return;
        }
        crate::notify::withdraw(id);
        let dismissed = self.dismiss_toast_silent(id);
        let cleared_unread = if let Some(t) = self.current_thread_mut()
            && t.unread
        {
            t.unread = false;
            true
        } else {
            false
        };
        if cleared_unread {
            self.save_soon(cx);
        }
        if dismissed || cleared_unread {
            cx.notify();
        }
    }

    /// Route a thread completion, attention prompt, or error according to
    /// category settings and smart focus visibility:
    /// - Active visible thread (`seen`): suppress duplicate banners and toasts;
    ///   play the category sound if `sound_when_focused` is enabled.
    /// - Out-of-view thread (`!seen`): play the category sound, post to the
    ///   system notification center, and surface an in-app toast card.
    pub(super) fn dispatch_notification(
        &mut self,
        thread_id: usize,
        kind: NotificationKind,
        title: String,
        project: &str,
        body: String,
        seen: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.settings.notification_category_enabled(kind) {
            return;
        }
        if !seen || self.settings.sound_when_focused_enabled() {
            crate::notify::play_sound(self.settings.sound_for(kind));
        }
        if !seen {
            crate::notify::post(thread_id, kind, &title, project, &body);
            self.push_toast(thread_id, kind, title, project, body, cx);
        }
    }

    fn push_toast(
        &mut self,
        thread_id: usize,
        kind: NotificationKind,
        title: String,
        project: &str,
        body: String,
        cx: &mut Context<Self>,
    ) {
        self.next_toast_seq = self.next_toast_seq.wrapping_add(1);
        let seq = self.next_toast_seq;
        self.toasts.retain(|t| t.thread_id != thread_id);
        self.toasts.push(InAppToast {
            seq,
            thread_id,
            kind,
            title: title.into(),
            project: project.to_string().into(),
            body: body.into(),
        });
        while self.toasts.len() > MAX_TOASTS {
            // Prefer evicting an older non-attention toast before an unanswered attention prompt.
            if let Some(pos) = self
                .toasts
                .iter()
                .position(|t| t.kind != NotificationKind::Attention)
            {
                self.toasts.remove(pos);
            } else {
                self.toasts.remove(0);
            }
        }
        if kind != NotificationKind::Attention {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(TOAST_AUTO_DISMISS).await;
                let _ = this.update(cx, |s, cx| {
                    let before = s.toasts.len();
                    s.toasts
                        .retain(|t| !(t.thread_id == thread_id && t.seq == seq));
                    if s.toasts.len() != before {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn open_toast_thread(
        &mut self,
        thread_id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_toast_silent(thread_id);
        if self.prefs_open {
            self.prefs_open = false;
            self.prefs_exiting = false;
            self.popup = None;
        }
        self.close_dashboard(cx);
        self.reveal_thread(thread_id, window, cx);
        if self.waiting_ask().is_some() {
            self.focus_ask = true;
        }
        cx.notify();
    }

    pub(super) fn toast_stack_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.toasts.is_empty() || self.is_rebuilding() {
            return None;
        }
        let colors = palette(cx);
        let mut stack = col()
            .id("notification-toast-stack")
            .debug_selector(|| "notification-toast-stack".into())
            .w(px(344.))
            .gap(px(8.));

        for toast in &self.toasts {
            let thread_id = toast.thread_id;
            let (accent_fg, accent_bg, glyph): (u32, u32, gpui_component::Icon) = match toast.kind {
                NotificationKind::Done => (colors.green, colors.green_tint, IconName::Check.into()),
                NotificationKind::Attention => (
                    colors.amber,
                    colors.amber_tint,
                    crate::icons::Glyph::CircleDot.into(),
                ),
                NotificationKind::Error => {
                    (colors.red, colors.red_tint, IconName::TriangleAlert.into())
                }
            };
            let action_label = match toast.kind {
                NotificationKind::Attention => "Respond",
                NotificationKind::Done | NotificationKind::Error => "Open",
            };

            let card = row()
                .id(("notification-toast", thread_id))
                .debug_selector(move || format!("notification-toast-{thread_id}"))
                .w_full()
                .px(px(12.))
                .py(px(10.))
                .gap(px(10.))
                .items_start()
                .rounded(px(10.))
                .bg(rgb(colors.popover))
                .border_1()
                .border_color(rgb(colors.popover_border))
                .shadow_lg()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.popover_hover)))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |s, _, window, cx| {
                    s.open_toast_thread(thread_id, window, cx);
                }))
                .child(
                    row()
                        .size(px(28.))
                        .mt(px(1.))
                        .flex_shrink_0()
                        .justify_center()
                        .rounded(px(7.))
                        .bg(rgb(accent_bg))
                        .border_1()
                        .border_color(Hsla::from(rgb(accent_fg)).opacity(0.28))
                        .child(glyph.size(px(14.)).text_color(rgb(accent_fg))),
                )
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(
                            row()
                                .min_w_0()
                                .gap(px(6.))
                                .child(semantic_pill(
                                    toast.kind.badge_label(),
                                    accent_fg,
                                    accent_bg,
                                ))
                                .when(!toast.project.is_empty(), |s| {
                                    s.child(
                                        one_line(toast.project.clone(), 16.)
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(crate::theme::scaled_ui(11.)))
                                            .text_color(rgb(colors.quiet)),
                                    )
                                }),
                        )
                        .child(
                            one_line(toast.title.clone(), 18.)
                                .w_full()
                                .text_size(px(crate::theme::scaled_ui(13.)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text)),
                        )
                        .child(
                            one_line(toast.body.clone(), 17.)
                                .w_full()
                                .text_size(px(crate::theme::scaled_ui(12.)))
                                .text_color(rgb(colors.muted)),
                        ),
                )
                .child(
                    row()
                        .flex_shrink_0()
                        .gap(px(4.))
                        .mt(px(1.))
                        .child(
                            row()
                                .h(px(22.))
                                .px(px(8.))
                                .rounded(px(6.))
                                .bg(rgb(colors.selected))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .text_size(px(crate::theme::scaled_ui(11.5)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text))
                                .child(action_label),
                        )
                        .child(
                            row()
                                .id(("dismiss-toast", thread_id))
                                .debug_selector(move || format!("dismiss-toast-{thread_id}"))
                                .size(px(22.))
                                .justify_center()
                                .rounded(px(6.))
                                .text_color(rgb(colors.quiet))
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    cx.stop_propagation();
                                    s.dismiss_toast(thread_id, cx);
                                }))
                                .child(icon(IconName::Close).size(px(12.))),
                        ),
                );

            stack = stack.child(crate::motion::pop_in(
                ("notification-toast-pop", toast.seq),
                card,
            ));
        }

        Some(
            deferred(
                div()
                    .absolute()
                    .bottom(px(36.))
                    .right(px(14.))
                    .occlude()
                    .child(stack),
            )
            .with_priority(5)
            .into_any_element(),
        )
    }
}
