//! The screen of a terminal as the server keeps it, so that a client can come and go.

use std::fmt::Write;
use std::sync::{Arc, Mutex};

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, TermMode, viewport_to_point};
use alacritty_terminal::vte::ansi::{Color, Processor, Rgb};

use crate::lock;

pub const HISTORY: usize = 5000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

impl Size {
    /// A size that programs and the terminal can work with, whatever a client asked for.
    pub fn new(cols: u16, rows: u16) -> Self {
        Size { cols: cols.clamp(2, 1000), rows: rows.clamp(1, 500) }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows.into()
    }
    fn screen_lines(&self) -> usize {
        self.rows.into()
    }
    fn columns(&self) -> usize {
        self.cols.into()
    }
}

/// What a program did besides printing.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Told {
    pub title: Option<String>,
    pub bell: bool,
    /// Answers to what the program asked its terminal.
    pub answers: String,
}

#[derive(Clone)]
pub struct Ear {
    told: Arc<Mutex<Told>>,
    size: Arc<Mutex<Size>>,
}

impl EventListener for Ear {
    fn send_event(&self, event: Event) {
        let mut told = lock(&self.told);
        match event {
            Event::Title(t) => told.title = Some(t.chars().filter(|c| !c.is_control()).take(300).collect()),
            Event::ResetTitle => told.title = Some(String::new()),
            Event::Bell => told.bell = true,
            Event::PtyWrite(text) => told.answers.push_str(&text),
            // Programs ask for the background to choose light or dark colors. 257 is the background.
            Event::ColorRequest(index, format) => {
                let v = if index == 257 { Rgb { r: 0x11, g: 0x15, b: 0x1c } } else { Rgb { r: 0xd7, g: 0xde, b: 0xe8 } };
                told.answers.push_str(&format(v));
            }
            Event::TextAreaSizeRequest(format) => {
                let s = *lock(&self.size);
                told.answers.push_str(&format(WindowSize { num_lines: s.rows, num_cols: s.cols, cell_width: 8, cell_height: 16 }));
            }
            // A program must not read the clipboard, and what it writes there is for the client to decide.
            _ => {}
        }
    }
}

pub struct Screen {
    term: Term<Ear>,
    parser: Processor,
    ear: Ear,
}

impl Screen {
    pub fn new(size: Size) -> Self {
        let ear = Ear { told: Default::default(), size: Arc::new(Mutex::new(size)) };
        let config = Config { scrolling_history: HISTORY, ..Default::default() };
        Screen { term: Term::new(config, &size, ear.clone()), parser: Processor::new(), ear }
    }

    pub fn feed(&mut self, data: &[u8]) -> Told {
        self.parser.advance(&mut self.term, data);
        std::mem::take(&mut lock(&self.ear.told))
    }

    pub fn resize(&mut self, size: Size) {
        *lock(&self.ear.size) = size;
        self.term.resize(size);
    }

    pub fn size(&self) -> Size {
        *lock(&self.ear.size)
    }

    /// For drawing it.
    pub fn term(&self) -> &Term<Ear> {
        &self.term
    }

    /// Looks further up (positive) or down in the history.
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    pub fn scroll_to_end(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// Begins to select at a cell of what is shown: 1 click for characters, 2 for a word, 3 for a line. `right`: the click
    /// was in the right half of the cell.
    pub fn select(&mut self, row: usize, column: usize, right: bool, clicks: usize) {
        let kind = match clicks {
            0 | 1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };
        let (at, side) = self.shown(row, column, right);
        self.term.selection = Some(Selection::new(kind, at, side));
    }

    pub fn select_to(&mut self, row: usize, column: usize, right: bool) {
        let (at, side) = self.shown(row, column, right);
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(at, side);
        }
    }

    pub fn unselect(&mut self) {
        self.term.selection = None;
    }

    pub fn selected(&self) -> Option<String> {
        self.term.selection_to_string().filter(|t| !t.is_empty())
    }

    fn shown(&self, row: usize, column: usize, right: bool) -> (Point, Side) {
        let grid = self.term.grid();
        let at = Point::new(row.min(grid.screen_lines() - 1), Column(column.min(grid.columns() - 1)));
        (viewport_to_point(grid.display_offset(), at), if right { Side::Right } else { Side::Left })
    }

    /// The text of the screen without colors.
    pub fn text(&self) -> String {
        let grid = self.term.grid();
        let mut out = String::new();
        for line in 0..grid.screen_lines() as i32 {
            let row = &grid[Line(line)];
            let text: String = (0..grid.columns()).map(|c| &row[Column(c)]).filter(|c| !spacer(c)).map(|c| c.c).collect();
            out.push_str(text.trim_end());
            out.push('\n');
        }
        out.truncate(out.trim_end().len());
        out
    }

    /// Output that puts an empty terminal of the same size into the state of this one, history included.
    pub fn snapshot(&self) -> Vec<u8> {
        let (grid, mode) = (self.term.grid(), *self.term.mode());
        let mut out = String::from("\x1bc");
        if mode.contains(TermMode::ALT_SCREEN) {
            out.push_str("\x1b[?1049h");
        }
        let (cols, last) = (grid.columns(), grid.bottommost_line().0);
        let mut style = Style::default();
        for line in grid.topmost_line().0..=last {
            let row = &grid[Line(line)];
            let wraps = row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            let end = if wraps { cols } else { (0..cols).rev().find(|&c| !blank(&row[Column(c)])).map_or(0, |c| c + 1) };
            for cell in (0..end).map(|c| &row[Column(c)]).filter(|c| !spacer(c)) {
                let next = Style::of(cell);
                if next != style {
                    next.write(&mut out);
                    style = next;
                }
                out.push(if cell.c == '\t' { ' ' } else { cell.c });
                cell.zerowidth().into_iter().flatten().for_each(|&c| out.push(c));
            }
            if !wraps && line < last {
                // The next line must not take over this one's background.
                if style != Style::default() {
                    out.push_str("\x1b[0m");
                    style = Style::default();
                }
                out.push_str("\r\n");
            }
        }
        let cursor = &grid.cursor;
        let _ = write!(out, "\x1b[{};{}H", cursor.point.line.0 + 1, cursor.point.column.0 + 1);
        Style::of(&cursor.template).write(&mut out);
        for (flag, number) in [
            (TermMode::APP_CURSOR, 1),
            (TermMode::MOUSE_REPORT_CLICK, 1000),
            (TermMode::MOUSE_DRAG, 1002),
            (TermMode::MOUSE_MOTION, 1003),
            (TermMode::FOCUS_IN_OUT, 1004),
            (TermMode::SGR_MOUSE, 1006),
            (TermMode::BRACKETED_PASTE, 2004),
        ] {
            if mode.contains(flag) {
                let _ = write!(out, "\x1b[?{number}h");
            }
        }
        if mode.contains(TermMode::APP_KEYPAD) {
            out.push_str("\x1b=");
        }
        if !mode.contains(TermMode::SHOW_CURSOR) {
            out.push_str("\x1b[?25l");
        }
        out.into_bytes()
    }
}

fn spacer(c: &Cell) -> bool {
    c.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
}

fn blank(c: &Cell) -> bool {
    c.c == ' ' && c.zerowidth().is_none() && Style::of(c) == Style::default()
}

#[derive(Clone, Copy, PartialEq)]
struct Style {
    fg: Color,
    bg: Color,
    flags: Flags,
}

impl Default for Style {
    fn default() -> Self {
        Style::of(&Cell::default())
    }
}

impl Style {
    fn of(cell: &Cell) -> Self {
        let kept = Flags::INVERSE | Flags::BOLD | Flags::ITALIC | Flags::DIM | Flags::HIDDEN | Flags::STRIKEOUT | Flags::ALL_UNDERLINES;
        Style { fg: cell.fg, bg: cell.bg, flags: cell.flags & kept }
    }

    fn write(&self, out: &mut String) {
        out.push_str("\x1b[0");
        for (flag, code) in [
            (Flags::BOLD, "1"),
            (Flags::DIM, "2"),
            (Flags::ITALIC, "3"),
            (Flags::UNDERLINE, "4"),
            (Flags::DOUBLE_UNDERLINE, "4:2"),
            (Flags::UNDERCURL, "4:3"),
            (Flags::DOTTED_UNDERLINE, "4:4"),
            (Flags::DASHED_UNDERLINE, "4:5"),
            (Flags::INVERSE, "7"),
            (Flags::HIDDEN, "8"),
            (Flags::STRIKEOUT, "9"),
        ] {
            if self.flags.contains(flag) {
                let _ = write!(out, ";{code}");
            }
        }
        for (color, base) in [(self.fg, 30), (self.bg, 40)] {
            let _ = match color {
                Color::Spec(c) => write!(out, ";{};2;{};{};{}", base + 8, c.r, c.g, c.b),
                Color::Indexed(i) => write!(out, ";{};5;{i}", base + 8),
                // The first 16 names are the 8 colors and the bright ones; the others are the defaults.
                Color::Named(n) if (n as usize) < 8 => write!(out, ";{}", base + n as usize),
                Color::Named(n) if (n as usize) < 16 => write!(out, ";{}", base + 52 + n as usize),
                Color::Named(_) => Ok(()),
            };
        }
        out.push('m');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(size: Size, input: &str) {
        let mut a = Screen::new(size);
        a.feed(input.as_bytes());
        let mut b = Screen::new(size);
        b.feed(&a.snapshot());
        assert_eq!(a.text(), b.text());
        assert_eq!(a.snapshot(), b.snapshot());
        assert_eq!(a.term.grid().cursor.point, b.term.grid().cursor.point);
        assert_eq!(a.term.grid().history_size(), b.term.grid().history_size());
        let cells = |s: &Screen| -> Vec<(char, Style)> {
            let g = s.term.grid();
            (g.topmost_line().0..=g.bottommost_line().0)
                .flat_map(|l| (0..g.columns()).map(move |c| (l, c)))
                .map(|(l, c)| {
                    let x = &g[Line(l)][Column(c)];
                    (x.c, Style::of(x))
                })
                .collect()
        };
        assert!(cells(&a) == cells(&b), "the cells differ for {input:?}");
    }

    #[test]
    fn a_snapshot_gives_the_same_screen() {
        let size = Size::new(20, 5);
        same(size, "");
        same(size, "plain\r\ntext");
        same(size, "\x1b[1;31mred\x1b[0m \x1b[48;2;1;2;3mbg   \x1b[0m\r\n\x1b[38;5;200;4;7mx");
        same(size, "a line that is longer than the screen is wide, so it wraps\r\nnext");
        same(size, "exactly twenty chars\r\nnext");
        same(size, "çğış 漢字 e\u{301} 🚀 and more 漢字漢字漢字漢字漢字");
        same(size, &(0..60).map(|i| format!("line {i}\r\n")).collect::<String>());
        same(size, "before\x1b[?1049h\x1b[2J\x1b[3;4Halt\x1b[?25l\x1b[?2004h\x1b[?1h\x1b[?1003h\x1b[?1006h");
        same(size, "\x1b[31;102mnamed \x1b[38;5;1;48;5;10mnumbered");
        same(size, "\x1b[44mfull\x1b[K\r\nnext");
    }

    #[test]
    fn a_program_gets_answers_and_tells_its_title() {
        let mut s = Screen::new(Size::new(80, 24));
        let told = s.feed(b"\x1b]0;\xe2\x9c\xb3 Task\x07\x1b[6n\x07\x1b]11;?\x07");
        assert_eq!(told.title.as_deref(), Some("✳ Task"));
        assert!(told.bell && told.answers.starts_with("\x1b[1;1R") && told.answers.contains("rgb:1111/1515/1c1c"));
        assert_eq!(s.feed(b"x"), Told::default());
    }

    #[test]
    fn sizes_have_limits() {
        assert_eq!(Size::new(0, 0), Size { cols: 2, rows: 1 });
        assert_eq!(Size::new(u16::MAX, u16::MAX), Size { cols: 1000, rows: 500 });
    }

    #[test]
    fn text_is_selected_by_characters_words_and_lines() {
        let mut s = Screen::new(Size::new(20, 5));
        s.feed("one two-three four\r\na line that is longer than the screen\r\nend".as_bytes());
        s.select(0, 0, false, 1);
        assert_eq!(s.selected(), None, "a click alone selects nothing");
        s.select_to(0, 2, true);
        assert_eq!(s.selected().as_deref(), Some("one"));
        s.select(0, 15, false, 2);
        assert_eq!(s.selected().as_deref(), Some("four"));
        s.select(2, 3, false, 3);
        assert_eq!(s.selected().as_deref().map(str::trim_end), Some("a line that is longer than the screen"), "a wrapped line is one line");
        s.select(0, 14, false, 1);
        s.select_to(99, 99, true);
        assert!(s.selected().is_some_and(|t| t.starts_with("four\n") && t.contains("end")));
        s.unselect();
        assert_eq!(s.selected(), None);
    }

    #[test]
    fn what_was_scrolled_away_can_be_selected() {
        let mut s = Screen::new(Size::new(20, 5));
        s.feed((0..30).map(|i| format!("line {i}\r\n")).collect::<String>().as_bytes());
        s.scroll(10);
        s.select(0, 0, false, 3);
        let first = s.selected().unwrap();
        s.scroll_to_end();
        assert_eq!(s.selected(), Some(first), "it stays on its text");
    }
}
