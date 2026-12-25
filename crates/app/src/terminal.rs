//! Draws a session's screen and takes what is typed.

use std::ops::Range;
use std::sync::{Arc, Mutex};

use gpui::{
    App, Bounds, ClipboardItem, Context, ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, Font, FontStyle, FontWeight, Hsla,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, ScrollDelta, ScrollEvent, StrikethroughStyle,
    TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, canvas, div, fill, font, point, prelude::*, px, rgb, size,
};
use rustro_core::alacritty_terminal::grid::Dimensions;
use rustro_core::alacritty_terminal::index::{Column, Line, Point as GridPoint};
use rustro_core::alacritty_terminal::term::TermMode;
use rustro_core::alacritty_terminal::term::cell::Flags;
use rustro_core::lock;
use rustro_core::screen::{Screen, Size};

use crate::link::Link;
use crate::{colors, keys};

const FONT_SIZE: Pixels = px(13.);
const LINE_HEIGHT: Pixels = px(18.);
pub const FAMILY: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(windows) {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};

pub struct TerminalView {
    link: Arc<Link>,
    pub session: Option<u32>,
    focus: FocusHandle,
    /// Text that an input method has not finished.
    marked: String,
    cell: gpui::Size<Pixels>,
    scrolled: f32,
    /// Where the text was drawn last.
    bounds: Bounds<Pixels>,
    pressed: Pressed,
}

/// Who gets the movements of the mouse until its button is up again.
#[derive(Clone, Copy, PartialEq)]
enum Pressed {
    No,
    Selecting,
    Program,
}

/// Cells next to each other that look the same.
struct Piece {
    column: usize,
    row: usize,
    text: String,
    run: TextRun,
}

struct Picture {
    backs: Vec<(usize, usize, usize, Hsla)>,
    pieces: Vec<Piece>,
    cursor: Option<(usize, usize)>,
}

fn picture(term: &rustro_core::alacritty_terminal::Term<rustro_core::screen::Ear>) -> Picture {
    let grid = term.grid();
    let offset = grid.display_offset() as i32;
    let mut out = Picture { backs: vec![], pieces: vec![], cursor: None };
    let base = font(FAMILY);
    let selected = term.selection.as_ref().and_then(|s| s.to_range(term));
    for row in 0..grid.screen_lines() {
        let line = &grid[Line(row as i32 - offset)];
        let mut open: Option<Piece> = None;
        for column in 0..grid.columns() {
            let cell = &line[Column(column)];
            let (front, mut back) = colors::of_cell(cell.fg, cell.bg, cell.flags);
            if selected.is_some_and(|s| s.contains(GridPoint::new(Line(row as i32 - offset), Column(column)))) {
                back = Some(rgb(colors::SELECTED).into());
            }
            if let Some(back) = back {
                match out.backs.last_mut() {
                    Some((r, _, end, color)) if *r == row && *end == column && *color == back => *end += 1,
                    _ => out.backs.push((row, column, column + 1, back)),
                }
            }
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let underlined = cell.flags.intersects(Flags::ALL_UNDERLINES);
            if cell.c == ' ' && !underlined && !cell.flags.contains(Flags::STRIKEOUT) {
                out.pieces.extend(open.take());
                continue;
            }
            let run = TextRun {
                len: 0,
                font: Font {
                    weight: if cell.flags.contains(Flags::BOLD) { FontWeight::BOLD } else { FontWeight::NORMAL },
                    style: if cell.flags.contains(Flags::ITALIC) { FontStyle::Italic } else { FontStyle::Normal },
                    ..base.clone()
                },
                color: front,
                background_color: None,
                underline: underlined.then(|| UnderlineStyle { thickness: px(1.), color: Some(front), wavy: cell.flags.contains(Flags::UNDERCURL) }),
                strikethrough: cell.flags.contains(Flags::STRIKEOUT).then(|| StrikethroughStyle { thickness: px(1.), color: Some(front) }),
            };
            // A piece is laid out with one width for every character: one that is wider or joined stands alone.
            let alone = cell.flags.contains(Flags::WIDE_CHAR) || cell.zerowidth().is_some();
            if alone || open.as_ref().is_some_and(|o| o.run != run) {
                out.pieces.extend(open.take());
            }
            let piece = open.get_or_insert_with(|| Piece { column, row, text: String::new(), run });
            piece.text.push(cell.c);
            piece.text.extend(cell.zerowidth().into_iter().flatten());
            if alone {
                out.pieces.extend(open.take());
            }
        }
        out.pieces.extend(open.take());
    }
    let cursor = grid.cursor.point;
    let row = cursor.line.0 + offset;
    if term.mode().contains(TermMode::SHOW_CURSOR) && (0..grid.screen_lines() as i32).contains(&row) {
        out.cursor = Some((row as usize, cursor.column.0));
    }
    out
}

impl TerminalView {
    pub fn new(link: Arc<Link>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = window.text_system();
        let id = text.resolve_font(&font(FAMILY));
        let width = text.advance(id, FONT_SIZE, 'm').map_or(px(8.), |s| s.width);
        TerminalView {
            link,
            session: None,
            focus: cx.focus_handle(),
            marked: String::new(),
            cell: size(width, LINE_HEIGHT),
            scrolled: 0.,
            bounds: Bounds::default(),
            pressed: Pressed::No,
        }
    }

    fn screen(&self) -> Option<Arc<Mutex<Screen>>> {
        self.link.screen(self.session?)
    }

    /// The row and column under the mouse, and whether it is in the right half of the cell.
    fn cell_at(&self, at: Point<Pixels>) -> (usize, usize, bool) {
        let column = ((at.x - self.bounds.origin.x) / self.cell.width).max(0.);
        let row = ((at.y - self.bounds.origin.y) / self.cell.height).max(0.);
        (row as usize, column as usize, column.fract() >= 0.5)
    }

    /// Tells a program that uses the mouse about it. False: it does not.
    fn tell_mouse(&self, code: u8, at: Point<Pixels>, up: bool) -> bool {
        let mode = self.mode();
        let Some(id) = self.session.filter(|_| mode.intersects(TermMode::MOUSE_MODE) && mode.contains(TermMode::SGR_MOUSE)) else { return false };
        let (row, column, _) = self.cell_at(at);
        let end = if up { 'm' } else { 'M' };
        let _ = self.link.client.typed(id, format!("\x1b[<{code};{};{}{end}", column + 1, row + 1).as_bytes());
        true
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.clone().focus(window, cx);
        if let Some(id) = self.session {
            self.link.claim(id);
        }
        let Some(screen) = self.screen() else { return };
        // Shift selects also where a program uses the mouse itself.
        self.pressed = if !event.modifiers.shift && self.tell_mouse(0, event.position, false) {
            lock(&screen).unselect();
            Pressed::Program
        } else {
            let (row, column, right) = self.cell_at(event.position);
            lock(&screen).select(row, column, right, event.click_count);
            Pressed::Selecting
        };
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        // The button may have come up outside of the window.
        if event.pressed_button != Some(MouseButton::Left) {
            self.pressed = Pressed::No;
        }
        match self.pressed {
            Pressed::No => {}
            Pressed::Selecting => {
                let (row, column, right) = self.cell_at(event.position);
                if let Some(screen) = self.screen() {
                    lock(&screen).select_to(row, column, right);
                }
                cx.notify();
            }
            Pressed::Program => {
                if self.mode().intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                    self.tell_mouse(32, event.position, false);
                }
            }
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        if std::mem::replace(&mut self.pressed, Pressed::No) == Pressed::Program {
            self.tell_mouse(0, event.position, true);
        }
    }

    fn mode(&self) -> TermMode {
        self.session.and_then(|id| self.link.screen(id)).map_or(TermMode::NONE, |s| *lock(&s).term().mode())
    }

    fn send(&mut self, data: &[u8], cx: &mut Context<Self>) {
        let Some(id) = self.session else { return };
        self.link.claim(id);
        if let Some(s) = self.link.screen(id) {
            let mut s = lock(&s);
            s.scroll_to_end();
            s.unselect();
        }
        let _ = self.link.client.typed(id, data);
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.modifiers.platform && key.key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                self.paste_text(&text, cx);
            }
            return cx.stop_propagation();
        }
        if key.modifiers.platform && key.key == "c" {
            if let Some(text) = self.screen().and_then(|s| lock(&s).selected()) {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            return cx.stop_propagation();
        }
        // While an input method is at work the keys are for it.
        if self.marked.is_empty()
            && let Some(data) = keys::bytes(key, self.mode())
        {
            self.send(&data, cx);
            cx.stop_propagation();
        }
    }

    fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let data = keys::paste(text, self.mode());
        self.send(&data, cx);
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some((id, screen)) = self.session.and_then(|id| Some((id, self.link.screen(id)?))) else { return };
        self.scrolled += match event.delta {
            ScrollDelta::Pixels(p) => p.y / self.cell.height,
            ScrollDelta::Lines(p) => p.y * 3.,
        };
        let lines = self.scrolled.trunc();
        self.scrolled -= lines;
        if lines == 0. {
            return;
        }
        let (mode, count) = (self.mode(), lines.abs() as usize);
        if mode.contains(TermMode::MOUSE_MODE) && mode.contains(TermMode::SGR_MOUSE) {
            let one = if lines > 0. { "\x1b[<64;1;1M" } else { "\x1b[<65;1;1M" };
            let _ = self.link.client.typed(id, one.repeat(count).as_bytes());
        } else if mode.contains(TermMode::ALT_SCREEN) {
            let one = if lines > 0. { "\x1b[A" } else { "\x1b[B" };
            let _ = self.link.client.typed(id, one.repeat(count).as_bytes());
        } else {
            lock(&screen).scroll(lines as i32);
        }
        cx.notify();
    }

    fn paint(view: &Entity<Self>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let (link, session, cell, focus, marked) = {
            let v = view.read(cx);
            (v.link.clone(), v.session, v.cell, v.focus.clone(), v.marked.clone())
        };
        window.handle_input(&focus, ElementInputHandler::new(bounds, view.clone()), cx);
        // Not a change that has to be drawn.
        view.update(cx, |v, _| v.bounds = bounds);
        let Some(id) = session else { return };
        link.show(id, Size::new((bounds.size.width / cell.width) as u16, (bounds.size.height / cell.height) as u16));
        let Some(screen) = link.screen(id) else { return };
        // The lock is held for the copy only, not while text is laid out.
        let picture = picture(lock(&screen).term());
        let at = |row: usize, column: usize| -> Point<Pixels> {
            point(bounds.origin.x + cell.width * column as f32, bounds.origin.y + cell.height * row as f32)
        };
        for (row, from, to, color) in picture.backs {
            window.paint_quad(fill(Bounds::new(at(row, from), size(cell.width * (to - from) as f32, cell.height)), color));
        }
        if let Some((row, column)) = picture.cursor {
            let mut color: Hsla = rgb(colors::ACCENT).into();
            color.a = if focus.is_focused(window) { 0.6 } else { 0.25 };
            window.paint_quad(fill(Bounds::new(at(row, column), cell), color));
        }
        for mut piece in picture.pieces {
            piece.run.len = piece.text.len();
            let line = window.text_system().shape_line(piece.text.into(), FONT_SIZE, &[piece.run], Some(cell.width));
            let _ = line.paint(at(piece.row, piece.column), cell.height, TextAlign::Left, None, window, cx);
        }
        if let Some((row, column)) = picture.cursor.filter(|_| !marked.is_empty()) {
            let color: Hsla = rgb(colors::TEXT).into();
            let run = TextRun {
                len: marked.len(),
                font: font(FAMILY),
                color,
                background_color: Some(rgb(colors::RAISED).into()),
                underline: Some(UnderlineStyle { thickness: px(1.), color: Some(color), wavy: false }),
                strikethrough: None,
            };
            let line = window.text_system().shape_line(marked.into(), FONT_SIZE, &[run], None);
            let _ = line.paint_background(at(row, column), cell.height, TextAlign::Left, None, window, cx);
            let _ = line.paint(at(row, column), cell.height, TextAlign::Left, None, window, cx);
        }
    }

    pub fn copy_screen(&self, cx: &App) {
        if let Some(s) = self.session.and_then(|id| self.link.screen(id)) {
            cx.write_to_clipboard(ClipboardItem::new_string(lock(&s).text()));
        }
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        div()
            .size_full()
            .p_2()
            .bg(rgb(colors::BACK))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_scroll(cx.listener(Self::scroll))
            .cursor_text()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .child(canvas(|_, _, _| (), move |bounds, (), window, cx| Self::paint(&view, bounds, window, cx)).size_full())
    }
}

/// The terminal keeps no text of its own for the system: what is finished goes to the program at once.
impl EntityInputHandler for TerminalView {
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

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.paste_text(&text, cx);
        }
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        self.send(text.as_bytes(), cx);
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

    /// Where the window of an input method goes: to the cursor.
    fn bounds_for_range(&mut self, _: Range<usize>, bounds: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let screen = self.link.screen(self.session?)?;
        let cursor = lock(&screen).term().grid().cursor.point;
        let at = point(bounds.origin.x + self.cell.width * cursor.column.0 as f32, bounds.origin.y + self.cell.height * cursor.line.0.max(0) as f32);
        Some(Bounds::new(at, self.cell))
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}
