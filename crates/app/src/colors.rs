//! The colors of the app and of terminals.

use gpui::{Hsla, Rgba, rgb};
use rustro_core::alacritty_terminal::term::cell::Flags;
use rustro_core::alacritty_terminal::vte::ansi::{Color, NamedColor};

pub const BACK: u32 = 0x11151c;
pub const SIDE: u32 = 0x0c1015;
pub const RAISED: u32 = 0x1a202a;
pub const LINE: u32 = 0x222a36;
pub const SELECTED: u32 = 0x2d4a63;
pub const TEXT: u32 = 0xd7dee8;
pub const FAINT: u32 = 0x7d8a9c;
pub const ACCENT: u32 = 0x5cc8d7;
pub const WORKING: u32 = 0xe5b567;
pub const WAITING: u32 = 0xf07178;
pub const DONE: u32 = 0x8fc98a;

const NAMED: [u32; 16] = [
    0x2a3240, 0xf07178, 0x8fc98a, 0xe5b567, 0x6fa8f0, 0xc792ea, 0x5cc8d7, 0xc3ccd8, //
    0x5a6678, 0xff8b92, 0xa9e0a3, 0xffd080, 0x8fc0ff, 0xdcb0ff, 0x80e4f0, 0xf4f7fb,
];

fn numbered(i: u8) -> u32 {
    match i {
        0..=15 => NAMED[usize::from(i)],
        16..=231 => {
            let i = u32::from(i) - 16;
            let part = |v: u32| if v == 0 { 0 } else { 55 + 40 * v };
            part(i / 36) << 16 | part(i / 6 % 6) << 8 | part(i % 6)
        }
        232.. => (8 + 10 * (u32::from(i) - 232)) * 0x010101,
    }
}

fn plain(color: Color) -> u32 {
    match color {
        Color::Spec(c) => u32::from(c.r) << 16 | u32::from(c.g) << 8 | u32::from(c.b),
        Color::Indexed(i) => numbered(i),
        Color::Named(NamedColor::Background) => BACK,
        Color::Named(n) if (n as usize) < 16 => NAMED[n as usize],
        Color::Named(_) => TEXT,
    }
}

/// Text and background of a cell; None: the background is the terminal's own.
pub fn of_cell(fg: Color, bg: Color, flags: Flags) -> (Hsla, Option<Hsla>) {
    let (mut front, mut back) = (plain(fg), plain(bg));
    if flags.contains(Flags::INVERSE) {
        std::mem::swap(&mut front, &mut back);
    }
    if flags.contains(Flags::HIDDEN) {
        front = back;
    }
    let mut front: Rgba = rgb(front);
    if flags.contains(Flags::DIM) {
        front.a = 0.65;
    }
    (front.into(), (back != BACK).then(|| rgb(back).into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_colors_are_xterms() {
        assert_eq!((numbered(16), numbered(231), numbered(196), numbered(232), numbered(255)), (0, 0xffffff, 0xff0000, 0x080808, 0xeeeeee));
    }
}
