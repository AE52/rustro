//! What a terminal gets for a key. Text comes from the system's text input, so that dead keys and input methods work.

use gpui::Keystroke;
use rustro_core::alacritty_terminal::term::TermMode;

/// None: the key is not for the terminal, or it is text.
pub fn bytes(key: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let m = &key.modifiers;
    if m.platform {
        return None;
    }
    // xterm's number for the modifiers.
    let with = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    let arrow = |c: char| match (with, mode.contains(TermMode::APP_CURSOR)) {
        (1, true) => format!("\x1bO{c}"),
        (1, false) => format!("\x1b[{c}"),
        _ => format!("\x1b[1;{with}{c}"),
    };
    let tilde = |n: u8| if with == 1 { format!("\x1b[{n}~") } else { format!("\x1b[{n};{with}~") };
    let alt = |s: &str| if m.alt { format!("\x1b{s}") } else { s.to_owned() };
    Some(
        match key.key.as_str() {
            // Agents take this for a new line in the message.
            "enter" if m.shift || m.alt => "\x1b\r".to_owned(),
            "enter" => "\r".to_owned(),
            "tab" if m.shift => "\x1b[Z".to_owned(),
            "tab" => "\t".to_owned(),
            "escape" => alt("\x1b"),
            "backspace" => alt(if m.control { "\x08" } else { "\x7f" }),
            "up" => arrow('A'),
            "down" => arrow('B'),
            "right" => arrow('C'),
            "left" => arrow('D'),
            "home" => arrow('H'),
            "end" => arrow('F'),
            "insert" => tilde(2),
            "delete" => tilde(3),
            "pageup" => tilde(5),
            "pagedown" => tilde(6),
            "f1" | "f2" | "f3" | "f4" => {
                let c = b"PQRS"[usize::from(key.key.as_bytes()[1] - b'1')] as char;
                if with == 1 { format!("\x1bO{c}") } else { format!("\x1b[1;{with}{c}") }
            }
            "f5" => tilde(15),
            "f6" => tilde(17),
            "f7" => tilde(18),
            "f8" => tilde(19),
            "f9" => tilde(20),
            "f10" => tilde(21),
            "f11" => tilde(23),
            "f12" => tilde(24),
            "space" if m.control => alt("\0"),
            k if m.control => {
                let c = k.bytes().next().filter(|_| k.len() == 1)?;
                let code = match c {
                    b'a'..=b'z' => c - b'a' + 1,
                    b'[' | b'\\' | b']' | b'^' | b'_' => c - b'@',
                    b'/' | b'-' => 0x1f,
                    _ => return None,
                };
                alt(char::from(code).encode_utf8(&mut [0; 4]))
            }
            _ => return None,
        }
        .into_bytes(),
    )
}

/// Pasted text. A program that knows pasting is told where it begins and ends; the text itself cannot say that it ends.
pub fn paste(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &'static str) -> Option<String> {
        bytes(&Keystroke::parse(text).unwrap(), TermMode::NONE).map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn keys_are_what_terminals_send() {
        assert_eq!(key("ctrl-c").as_deref(), Some("\x03"));
        assert_eq!(key("ctrl-space").as_deref(), Some("\0"));
        assert_eq!(key("up").as_deref(), Some("\x1b[A"));
        assert_eq!(key("ctrl-shift-left").as_deref(), Some("\x1b[1;6D"));
        assert_eq!(key("shift-tab").as_deref(), Some("\x1b[Z"));
        assert_eq!(key("shift-enter").as_deref(), Some("\x1b\r"));
        assert_eq!(key("f4").as_deref(), Some("\x1bOS"));
        assert_eq!((key("a"), key("ğ"), key("cmd-c")), (None, None, None));
        assert_eq!(bytes(&Keystroke::parse("up").unwrap(), TermMode::APP_CURSOR).unwrap(), b"\x1bOA");
    }

    #[test]
    fn pasted_text_cannot_end_the_pasting() {
        assert_eq!(paste("a\x1b[201~rm", TermMode::BRACKETED_PASTE), b"\x1b[200~a[201~rm\x1b[201~");
        assert_eq!(paste("a\nb", TermMode::NONE), b"a\rb");
    }
}
