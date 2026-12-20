use crate::tool_window::ToolWindow;
use crate::{TermReplaceReviewRequest, locale::Language, shell::Workspace, widgets::*};
use gpui::{prelude::*, *};
use gpui_component::input::{Input, InputEvent, InputState};
use openless_core::SessionId;
use std::ops::Range;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplaceHistoryEntry {
    previous_text: String,
    from: String,
    to: String,
    count: usize,
}

pub(crate) fn utf16_range_to_byte_range(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    if range.end <= range.start {
        return None;
    }
    let mut utf16_offset = 0usize;
    let mut start_byte = None;
    let mut end_byte = None;
    for (byte_idx, ch) in text.char_indices() {
        if utf16_offset == range.start && start_byte.is_none() {
            start_byte = Some(byte_idx);
        }
        if utf16_offset == range.end && end_byte.is_none() {
            end_byte = Some(byte_idx);
            break;
        }
        utf16_offset += ch.len_utf16();
    }
    if utf16_offset == range.start && start_byte.is_none() {
        start_byte = Some(text.len());
    }
    if utf16_offset == range.end && end_byte.is_none() {
        end_byte = Some(text.len());
    }
    let start = start_byte?;
    let end = end_byte?;
    (end > start && text.is_char_boundary(start) && text.is_char_boundary(end)).then_some(start..end)
}

pub(crate) fn extract_selected_search_query(text: &str, range: Range<usize>) -> Option<String> {
    if range.end <= range.start
        || range.end > text.len()
        || !text.is_char_boundary(range.start)
        || !text.is_char_boundary(range.end)
    {
        return None;
    }
    let selected = &text[range];
    if selected.trim().is_empty() {
        return None;
    }
    Some(selected.to_owned())
}

pub(crate) fn count_term_matches(text: &str, query: &str) -> usize {
    if query.is_empty() {
        return 0;
    }
    text.matches(query).count()
}

pub(crate) fn replace_all_term_occurrences(
    text: &str,
    query: &str,
    replacement: &str,
) -> (String, usize) {
    if query.is_empty() {
        return (text.to_owned(), 0);
    }
    let count = count_term_matches(text, query);
    if count == 0 {
        return (text.to_owned(), 0);
    }
    (text.replace(query, replacement), count)
}

pub(crate) fn replace_selected_occurrence(
    text: &str,
    query: &str,
    replacement: &str,
    range: Range<usize>,
) -> (String, usize) {
    if query.is_empty()
        || range.end <= range.start
        || range.end > text.len()
        || !text.is_char_boundary(range.start)
        || !text.is_char_boundary(range.end)
        || &text[range.clone()] != query
    {
        return (text.to_owned(), 0);
    }
    let mut next = String::with_capacity(text.len() - (range.end - range.start) + replacement.len());
    next.push_str(&text[..range.start]);
    next.push_str(replacement);
    next.push_str(&text[range.end..]);
    (next, 1)
}

pub(super) struct Review {
    id: SessionId,
    window: ToolWindow<Panel>,
}

impl Review {
    pub(super) fn dismiss(self, cx: &mut App) {
        self.window.dismiss(cx);
    }
}

pub(crate) struct Panel {
    id: SessionId,
    polished: bool,
    reply: Option<tokio::sync::oneshot::Sender<Option<String>>>,
    editor: Entity<InputState>,
    find: Entity<InputState>,
    replace: Entity<InputState>,
    selection_range: Option<Range<usize>>,
    undo_stack: Vec<ReplaceHistoryEntry>,
    copied: bool,
    copy_generation: u64,
    settled: bool,
    lang: Language,
    p: Palette,
    _subscriptions: Vec<Subscription>,
}

impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(None);
        }
    }
}

impl Workspace {
    pub(crate) fn open_term_replace_review(
        &mut self,
        request: TermReplaceReviewRequest,
        cx: &mut Context<Self>,
    ) {
        if let Some(previous) = self.overlay.term_replace.take() {
            previous.dismiss(cx);
        }
        let id = request.session_id;
        match Panel::open(request, self.lang, self.p, cx) {
            Ok(window) => {
                let _ = window.handle.update(cx, |_, w, _| {
                    #[cfg(target_os = "macos")]
                    super::platform::pin_review(w);
                    w.activate_window();
                });
                cx.activate(true);
                self.overlay.term_replace = Some(Review { id, window });
                if self
                    .overlay
                    .frame
                    .as_ref()
                    .is_some_and(|f| !f.state.selection_polish && !f.leaving)
                {
                    self.dismiss_after(0, cx);
                }
            }
            Err(error) => {
                log::warn!("[term-replace-review] failed to open review window: {error}");
                self.toast(error.to_string(), true, cx);
            }
        }
    }

    pub(crate) fn cancel_term_replace_review(&mut self, id: SessionId, cx: &mut Context<Self>) {
        if self
            .overlay
            .term_replace
            .as_ref()
            .is_some_and(|review| review.id == id)
            && let Some(review) = self.overlay.term_replace.take()
        {
            review.dismiss(cx);
        }
    }
}

impl Panel {
    fn open(
        request: TermReplaceReviewRequest,
        lang: Language,
        p: Palette,
        cx: &mut App,
    ) -> anyhow::Result<ToolWindow<Self>> {
        ToolWindow::open(
            lang.t("termReplaceReview.title"),
            [680., 476.],
            [480., 360.],
            cx,
            move |w, cx| {
                let editor = cx.new(|cx| {
                    InputState::new(w, cx)
                        .multi_line(true)
                        .soft_wrap(true)
                        .default_value(request.text)
                });
                let find = cx.new(|cx| {
                    InputState::new(w, cx).placeholder(lang.t("termReplaceReview.findPlaceholder"))
                });
                let replace = cx.new(|cx| {
                    InputState::new(w, cx)
                        .placeholder(lang.t("termReplaceReview.replacePlaceholder"))
                });
                editor.update(cx, |v, cx| v.focus(w, cx));

                let editor_sub = cx.subscribe(&editor, |s: &mut Self, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        s.selection_range = None;
                        cx.notify();
                    }
                });
                let find_sub = cx.subscribe(&find, |_: &mut Self, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                });
                let replace_sub =
                    cx.subscribe_in(&replace, w, |s: &mut Self, _, event: &InputEvent, w, cx| {
                        match event {
                            InputEvent::Change => cx.notify(),
                            InputEvent::PressEnter { secondary: false } => {
                                s.replace_all(w, cx);
                            }
                            InputEvent::PressEnter { secondary: true } => {
                                s.confirm(w, cx);
                            }
                            _ => {}
                        }
                    });

                Self {
                    id: request.session_id,
                    polished: request.polished,
                    reply: Some(request.reply),
                    editor,
                    find,
                    replace,
                    selection_range: None,
                    undo_stack: Vec::new(),
                    copied: false,
                    copy_generation: 0,
                    settled: false,
                    lang,
                    p,
                    _subscriptions: vec![editor_sub, find_sub, replace_sub],
                }
            },
            |panel, _, _| {
                if let Some(reply) = panel.reply.take() {
                    let _ = reply.send(None);
                }
                panel.settled = true;
                true
            },
        )
    }

    fn sync_selection_from_editor(
        &mut self,
        focus_replace_on_match: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settled {
            return;
        }
        let text = self.editor.read(cx).value().to_string();
        let selected_utf16 = self
            .editor
            .update(cx, |input, cx| input.selected_text_range(true, w, cx));
        let byte_range = selected_utf16
            .and_then(|selection| utf16_range_to_byte_range(&text, selection.range));
        self.selection_range = byte_range.clone();
        if let Some(range) = byte_range
            && let Some(query) = extract_selected_search_query(&text, range)
        {
            self.find
                .update(cx, |input, cx| input.set_value(query, w, cx));
            if focus_replace_on_match {
                self.replace.update(cx, |input, cx| input.focus(w, cx));
            }
        }
        cx.notify();
    }

    fn replace_all(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.settled {
            return;
        }
        let query = self.find.read(cx).value().to_string();
        if query.is_empty() {
            return;
        }
        let text = self.editor.read(cx).value().to_string();
        let replacement = self.replace.read(cx).value().to_string();
        let (next_text, count) = replace_all_term_occurrences(&text, &query, &replacement);
        if count == 0 {
            return;
        }
        self.undo_stack.push(ReplaceHistoryEntry {
            previous_text: text,
            from: query,
            to: replacement,
            count,
        });
        self.editor
            .update(cx, |input, cx| input.set_value(next_text, w, cx));
        self.find.update(cx, |input, cx| input.set_value("", w, cx));
        self.replace
            .update(cx, |input, cx| input.set_value("", w, cx));
        self.selection_range = None;
        self.editor.update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }

    fn replace_selected(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.settled {
            return;
        }
        let Some(range) = self.selection_range.clone() else {
            return;
        };
        let query = self.find.read(cx).value().to_string();
        if query.is_empty() {
            return;
        }
        let text = self.editor.read(cx).value().to_string();
        let replacement = self.replace.read(cx).value().to_string();
        let (next_text, count) = replace_selected_occurrence(&text, &query, &replacement, range);
        if count == 0 {
            return;
        }
        self.undo_stack.push(ReplaceHistoryEntry {
            previous_text: text,
            from: query,
            to: replacement,
            count,
        });
        self.editor
            .update(cx, |input, cx| input.set_value(next_text, w, cx));
        self.find.update(cx, |input, cx| input.set_value("", w, cx));
        self.replace
            .update(cx, |input, cx| input.set_value("", w, cx));
        self.selection_range = None;
        self.editor.update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }

    fn undo(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.settled {
            return;
        }
        let Some(last) = self.undo_stack.pop() else {
            return;
        };
        self.editor
            .update(cx, |input, cx| input.set_value(last.previous_text, w, cx));
        self.find
            .update(cx, |input, cx| input.set_value(last.from, w, cx));
        self.replace
            .update(cx, |input, cx| input.set_value(last.to, w, cx));
        self.selection_range = None;
        cx.notify();
    }

    fn copy_all(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value().to_string();
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = true;
        self.copy_generation = self.copy_generation.wrapping_add(1);
        let generation = self.copy_generation;
        cx.spawn_in(w, async move |view, cx| {
            Timer::after(Duration::from_millis(1500)).await;
            let _ = view.update(cx, |s, cx| {
                if s.copy_generation == generation {
                    s.copied = false;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn cancel(&mut self, w: &mut Window, _cx: &mut Context<Self>) {
        if self.settled {
            return;
        }
        self.settled = true;
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(None);
        }
        w.remove_window();
    }

    fn confirm(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.settled {
            return;
        }
        let text = self.editor.read(cx).value().to_string();
        self.settled = true;
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(Some(text));
        }
        w.remove_window();
    }
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.p;
        let l = self.lang;
        let text = self.editor.read(cx).value();
        let find_query = self.find.read(cx).value();
        let match_count = count_term_matches(text.as_ref(), find_query.as_ref());
        let selection_matches_query = self
            .selection_range
            .as_ref()
            .filter(|_| !find_query.is_empty())
            .and_then(|range| text.as_ref().get(range.clone()))
            .is_some_and(|slice| slice == find_query.as_ref());
        let can_replace_all = !self.settled && !find_query.is_empty() && match_count > 0;
        let can_undo = !self.settled && !self.undo_stack.is_empty();
        let can_copy = !self.settled && !text.is_empty();

        let description = if self.polished {
            l.t("termReplaceReview.descriptionPolished")
        } else {
            l.t("termReplaceReview.descriptionRaw")
        };

        let match_badge = row()
            .px(dp(8.))
            .py(dp(2.))
            .rounded(radius::sm())
            .bg(if match_count > 0 { p.subtle } else { p.surface })
            .child(
                label(
                    l.count("termReplaceReview.matchCount", match_count),
                    11.5,
                    if match_count > 0 { p.blue } else { p.muted },
                )
                .font_weight(FontWeight::MEDIUM),
            );

        let editor_col = col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(dp(8.))
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .gap(dp(8.))
                    .child(
                        label(l.t("termReplaceReview.editorLabel"), 12.5, p.ink)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(label(l.t("termReplaceReview.selectHint"), 11.5, p.muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|s, _, w, cx| s.sync_selection_from_editor(true, w, cx)),
                    )
                    .on_key_up(cx.listener(|s, _, w, cx| s.sync_selection_from_editor(false, w, cx)))
                    .child(crate::access::input(
                        div().size_full().child(
                            Input::new(&self.editor)
                                .size_full()
                                // Reserve space inside the editor for the overlay scrollbar.
                                .pr(dp(24.))
                                .disabled(self.settled),
                        ),
                        &self.editor,
                        l.t("termReplaceReview.editorLabel"),
                        false,
                        self.settled,
                    )),
            );

        let mut replace_actions = row().gap(dp(8.)).child(
            p.primary("replace-all", l.t("termReplaceReview.replaceAll"))
                .flex_1()
                .when(!can_replace_all, |d| d.opacity(0.45).cursor_default())
                .when(can_replace_all, |d| {
                    d.on_press(cx.listener(|s, _, w, cx| s.replace_all(w, cx)))
                }),
        );
        if selection_matches_query && match_count > 1 {
            replace_actions = replace_actions.child(
                p.button("replace-selected", l.t("termReplaceReview.replaceSelected"))
                    .on_press(cx.listener(|s, _, w, cx| s.replace_selected(w, cx))),
            );
        }

        let replace_card = p
            .card()
            .p(dp(12.))
            .gap(dp(10.))
            .child(
                col()
                    .gap(dp(6.))
                    .child(
                        row()
                            .justify_between()
                            .items_center()
                            .gap(dp(6.))
                            .child(
                                label(l.t("termReplaceReview.findLabel"), 12., p.ink)
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(match_badge),
                    )
                    .child(crate::access::input(
                        div().child(Input::new(&self.find).disabled(self.settled)),
                        &self.find,
                        l.t("termReplaceReview.findLabel"),
                        false,
                        self.settled,
                    )),
            )
            .child(
                col()
                    .gap(dp(6.))
                    .child(
                        label(l.t("termReplaceReview.replaceLabel"), 12., p.ink)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(crate::access::input(
                        div().child(Input::new(&self.replace).disabled(self.settled)),
                        &self.replace,
                        l.t("termReplaceReview.replaceLabel"),
                        false,
                        self.settled,
                    )),
            )
            .child(replace_actions);

        let empty_replacement = l.t("termReplaceReview.emptyReplacement");
        let history_card = p
            .card()
            .p(dp(12.))
            .flex_1()
            .min_h_0()
            .gap(dp(8.))
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .gap(dp(6.))
                    .child(
                        label(
                            l.count("termReplaceReview.historyLabel", self.undo_stack.len()),
                            12.,
                            p.ink,
                        )
                        .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        p.button("undo-replace", l.t("termReplaceReview.undo"))
                            .h(dp(26.))
                            .px(dp(8.))
                            .text_size(dp(12.))
                            .when(!can_undo, |d| d.opacity(0.45).cursor_default())
                            .when(can_undo, |d| {
                                d.on_press(cx.listener(|s, _, w, cx| s.undo(w, cx)))
                            }),
                    ),
            )
            .child(
                col()
                    .id("replace-history-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(dp(6.))
                    .children(self.undo_stack.iter().rev().enumerate().map(|(idx, item)| {
                        let target = if item.to.is_empty() {
                            empty_replacement.as_ref()
                        } else {
                            item.to.as_str()
                        };
                        row()
                            .id(("history-chip", idx))
                            .justify_between()
                            .items_center()
                            .gap(dp(6.))
                            .px(dp(8.))
                            .py(dp(5.))
                            .rounded(radius::sm())
                            .bg(p.surface)
                            .child(
                                label(format!("{} → {}", item.from, target), 12., p.text)
                                    .min_w_0()
                                    .flex_1()
                                    .overflow_hidden()
                                    .text_ellipsis(),
                            )
                            .child(
                                label(format!("×{}", item.count), 11.5, p.muted)
                                    .flex_shrink_0(),
                            )
                    })),
            );

        let sidebar = col()
            .w(dp(256.))
            .flex_shrink_0()
            .min_h_0()
            .gap(dp(10.))
            .child(replace_card)
            .child(history_card);

        let footer = row()
            .justify_between()
            .items_center()
            .gap(dp(10.))
            .child(
                p.button(
                    "copy-all",
                    if self.copied {
                        l.t("common.copied")
                    } else {
                        l.t("termReplaceReview.copyAll")
                    },
                )
                .when(!can_copy, |d| d.opacity(0.45).cursor_default())
                .when(can_copy, |d| {
                    d.on_press(cx.listener(|s, _, w, cx| s.copy_all(w, cx)))
                }),
            )
            .child(
                row()
                    .gap(dp(9.))
                    .child(
                        p.button("cancel-review", l.t("termReplaceReview.cancel"))
                            .on_press(cx.listener(|s, _, w, cx| s.cancel(w, cx))),
                    )
                    .child(
                        p.primary("confirm-insert", l.t("termReplaceReview.confirmAndInsert"))
                            .on_press(cx.listener(|s, _, w, cx| s.confirm(w, cx))),
                    ),
            );

        let body = col()
            .size_full()
            .p(dp(20.))
            .bg(p.bg)
            .gap(dp(12.))
            .capture_action(cx.listener(|s, _: &crate::Close, w, cx| {
                cx.stop_propagation();
                s.cancel(w, cx);
            }))
            .capture_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| {
                if s.settled {
                    return;
                }
                if event.keystroke.key == "escape" {
                    s.cancel(w, cx);
                    cx.stop_propagation();
                } else if event.keystroke.key == "enter" && event.keystroke.modifiers.secondary() {
                    s.confirm(w, cx);
                    cx.stop_propagation();
                }
            }))
            .child(paragraph(description, 12.5, p.secondary))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .gap(dp(14.))
                    .child(editor_col.h_full())
                    .child(sidebar.h_full()),
            )
            .child(footer);

        crate::access::root(body, self.id.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        count_term_matches, extract_selected_search_query, replace_all_term_occurrences,
        replace_selected_occurrence, utf16_range_to_byte_range,
    };

    #[test]
    fn utf16_selection_maps_cjk_and_surrogate_pairs_accurately() {
        let text = "Hello 汉字🚀世界";
        // "Hello " = 6 utf16, "汉字" = 2 utf16, "🚀" = 2 utf16, "世界" = 2 utf16
        let range = utf16_range_to_byte_range(text, 6..10).unwrap();
        assert_eq!(&text[range.clone()], "汉字🚀");
        assert_eq!(
            extract_selected_search_query(text, range).as_deref(),
            Some("汉字🚀")
        );
    }

    #[test]
    fn extract_selected_search_query_ignores_empty_or_whitespace() {
        assert_eq!(extract_selected_search_query("foo   bar", 3..6), None);
        assert_eq!(extract_selected_search_query("foo bar", 2..2), None);
    }

    #[test]
    fn replace_all_and_replace_selected_work_on_utf8_terms() {
        let text = "普希拉和普希拉在一起";
        assert_eq!(count_term_matches(text, "普希拉"), 2);
        let (all, count) = replace_all_term_occurrences(text, "普希拉", "凯因");
        assert_eq!(count, 2);
        assert_eq!(all, "凯因和凯因在一起");

        let first_end = "普希拉".len();
        let (single, single_count) =
            replace_selected_occurrence(text, "普希拉", "凯因", 0..first_end);
        assert_eq!(single_count, 1);
        assert_eq!(single, "凯因和普希拉在一起");
    }
}
