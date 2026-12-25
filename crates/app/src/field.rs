//! A line of text to fill in.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Pixels, Point,
    Render, SharedString, UTF16Selection, Window, canvas, div, prelude::*, px, rgb,
};

use crate::colors;

pub enum Done {
    Entered(String),
    Left,
}

/// The text only changes at its end; that is enough for a name.
pub struct Field {
    focus: FocusHandle,
    hint: SharedString,
    text: String,
    marked: String,
}

impl EventEmitter<Done> for Field {}

impl Field {
    pub fn new(hint: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Field { focus: cx.focus_handle(), hint: hint.into(), text: String::new(), marked: String::new() }
    }

    pub fn text(&self) -> &str {
        self.text.trim()
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.text.clear();
        self.marked.clear();
        cx.notify();
    }

    fn add(&mut self, text: &str, cx: &mut Context<Self>) {
        self.marked.clear();
        self.text.extend(text.chars().filter(|c| !c.is_control()));
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.marked.is_empty() {
            return;
        }
        let key = &event.keystroke;
        match key.key.as_str() {
            "enter" => cx.emit(Done::Entered(self.text.trim().to_owned())),
            "escape" => cx.emit(Done::Left),
            "backspace" if key.modifiers.platform => self.text.clear(),
            "backspace" => drop(self.text.pop()),
            "v" if key.modifiers.platform => {
                if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    self.add(&text, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Focusable for Field {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Field {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (view, focus) = (cx.entity(), self.focus.clone());
        let focused = self.focus.is_focused(window);
        let empty = self.text.is_empty() && self.marked.is_empty();
        div()
            .relative()
            .flex()
            .items_center()
            .h(px(26.))
            .px_2()
            .rounded_sm()
            .bg(rgb(colors::BACK))
            .border_1()
            .border_color(rgb(if focused { colors::ACCENT } else { colors::LINE }))
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .child(if empty {
                div().whitespace_nowrap().text_color(rgb(colors::FAINT)).child(self.hint.clone())
            } else {
                div().whitespace_nowrap().child(format!("{}{}", self.text, self.marked))
            })
            .when(focused, |d| d.child(div().flex_none().w(px(1.)).h(px(14.)).bg(rgb(colors::ACCENT))))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, view), cx);
                    },
                )
                .absolute()
                .size_full(),
            )
    }
}

impl EntityInputHandler for Field {
    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        None
    }
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let end = self.marked.encode_utf16().count();
        Some(UTF16Selection { range: end..end, reversed: false })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.marked.is_empty()).then(|| 0..self.marked.encode_utf16().count())
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked.clear();
    }
    fn paste(&mut self, item: ClipboardItem, _: &mut Window, cx: &mut Context<Self>) {
        self.add(&item.text().unwrap_or_default(), cx);
    }
    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.add(text, cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = text.to_owned();
        cx.notify();
    }
    fn bounds_for_range(&mut self, _: Range<usize>, bounds: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }
    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}
