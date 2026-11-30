//! Key handling: converts winit key events to [`hl_keymap::KeyPress`] and
//! decides whether an unbound press types text.
//!
//! The bindings themselves live in `.sublime-keymap` files (see
//! `hl_keymap::Keymap`); nothing is hard-coded here.
//!
//! # Conversion
//!
//! * With none of Ctrl, Alt or Super held the press is the character the key
//!   produced (`(`, `A`): Sublime bindings for symbols and capitals are
//!   written that way, and `KeyPress` normalisation drops the shift that
//!   produced them.
//! * With Ctrl, Alt or Super held the *base* key is used
//!   (`key_without_modifiers`: Option+W is `w`, not a composed glyph) with the
//!   shift flag, so `super+shift+[` is `[` plus shift.
//! * Named keys map to their Sublime names; Enter and `+ - * / .` and digits on
//!   the numeric keypad map to the `keypad_*` keys.

use hl_keymap::{Key, KeyPress, Modifiers, Platform};
use winit::event::KeyEvent;
use winit::keyboard::{Key as WKey, KeyLocation, ModifiersState, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

/// The platform this binary runs on.
pub const fn current_platform() -> Platform {
    if cfg!(target_os = "macos") {
        Platform::Osx
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else {
        Platform::Linux
    }
}

/// Converts winit modifier state.
pub fn modifiers(m: ModifiersState) -> Modifiers {
    Modifiers {
        ctrl: m.control_key(),
        alt: m.alt_key(),
        shift: m.shift_key(),
        super_: m.super_key(),
    }
}

/// The key press for a winit event, or `None` for keys with no Sublime name
/// (modifiers alone, media keys, dead keys, ...).
pub fn press_from_event(ev: &KeyEvent, mods: ModifiersState) -> Option<KeyPress> {
    press_from_parts(
        &ev.logical_key,
        &ev.key_without_modifiers(),
        ev.location,
        mods,
    )
}

/// [`press_from_event`] on its parts (testable without a real event).
pub fn press_from_parts(
    logical: &WKey,
    base: &WKey,
    location: KeyLocation,
    mods: ModifiersState,
) -> Option<KeyPress> {
    let m = modifiers(mods);
    let chord_mods = m.ctrl || m.alt || m.super_;
    let key = if chord_mods { base } else { logical };
    let key = match key {
        WKey::Named(n) => named_key(*n, location)?,
        WKey::Character(s) => {
            let mut it = s.chars();
            let c = it.next()?;
            if it.next().is_some() {
                return None;
            }
            if location == KeyLocation::Numpad {
                keypad_key(c).unwrap_or(Key::Char(c))
            } else {
                Key::Char(c)
            }
        }
        _ => return None,
    };
    Some(KeyPress::new(key, m))
}

fn keypad_key(c: char) -> Option<Key> {
    Some(match c {
        '0'..='9' => Key::KeypadDigit(c as u8 - b'0'),
        '.' => Key::KeypadPeriod,
        '/' => Key::KeypadDivide,
        '*' => Key::KeypadMultiply,
        '-' => Key::KeypadMinus,
        '+' => Key::KeypadPlus,
        _ => return None,
    })
}

fn named_key(n: NamedKey, location: KeyLocation) -> Option<Key> {
    Some(match n {
        NamedKey::ArrowLeft => Key::Left,
        NamedKey::ArrowRight => Key::Right,
        NamedKey::ArrowUp => Key::Up,
        NamedKey::ArrowDown => Key::Down,
        NamedKey::Home => Key::Home,
        NamedKey::End => Key::End,
        NamedKey::PageUp => Key::PageUp,
        NamedKey::PageDown => Key::PageDown,
        NamedKey::Backspace => Key::Backspace,
        NamedKey::Delete => Key::Delete,
        NamedKey::Enter if location == KeyLocation::Numpad => Key::KeypadEnter,
        NamedKey::Enter => Key::Enter,
        NamedKey::Tab => Key::Tab,
        NamedKey::Escape => Key::Escape,
        NamedKey::Space => Key::Space,
        NamedKey::Insert => Key::Insert,
        NamedKey::Pause => Key::Pause,
        NamedKey::PrintScreen => Key::PrintScreen,
        NamedKey::ContextMenu => Key::ContextMenu,
        NamedKey::Clear => Key::Clear,
        NamedKey::BrowserBack => Key::BrowserBack,
        NamedKey::BrowserForward => Key::BrowserForward,
        NamedKey::BrowserRefresh => Key::BrowserRefresh,
        NamedKey::BrowserStop => Key::BrowserStop,
        NamedKey::BrowserSearch => Key::BrowserSearch,
        NamedKey::BrowserHome => Key::BrowserHome,
        NamedKey::F1 => Key::F(1),
        NamedKey::F2 => Key::F(2),
        NamedKey::F3 => Key::F(3),
        NamedKey::F4 => Key::F(4),
        NamedKey::F5 => Key::F(5),
        NamedKey::F6 => Key::F(6),
        NamedKey::F7 => Key::F(7),
        NamedKey::F8 => Key::F(8),
        NamedKey::F9 => Key::F(9),
        NamedKey::F10 => Key::F(10),
        NamedKey::F11 => Key::F(11),
        NamedKey::F12 => Key::F(12),
        NamedKey::F13 => Key::F(13),
        NamedKey::F14 => Key::F(14),
        NamedKey::F15 => Key::F(15),
        NamedKey::F16 => Key::F(16),
        NamedKey::F17 => Key::F(17),
        NamedKey::F18 => Key::F(18),
        NamedKey::F19 => Key::F(19),
        NamedKey::F20 => Key::F(20),
        _ => return None,
    })
}

/// Text to insert for an unbound key press, if any. Text is not inserted
/// while the primary modifier (or macOS Ctrl) is held; Ctrl+Alt (AltGr on
/// Windows) and macOS Alt still produce text.
pub fn insertable_text(platform: Platform, mods: Modifiers, text: &str) -> Option<&str> {
    let blocked = match platform {
        Platform::Osx => mods.super_ || mods.ctrl,
        Platform::Windows | Platform::Linux => mods.super_ || (mods.ctrl && !mods.alt),
    };
    if blocked || text.is_empty() || text.chars().any(char::is_control) {
        None
    } else {
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(s: &str) -> WKey {
        WKey::Character(s.into())
    }
    fn press(logical: WKey, base: WKey, loc: KeyLocation, mods: ModifiersState) -> Option<String> {
        press_from_parts(&logical, &base, loc, mods).map(|p| p.to_sublime_string())
    }
    const STD: KeyLocation = KeyLocation::Standard;

    #[test]
    fn plain_and_shifted_text_keys() {
        let none = ModifiersState::empty();
        assert_eq!(press(ch("a"), ch("a"), STD, none).as_deref(), Some("a"));
        // Shift+a produces "A": bound as shift+a.
        assert_eq!(
            press(ch("A"), ch("a"), STD, ModifiersState::SHIFT).as_deref(),
            Some("shift+a")
        );
        // Shift+9 produces "(": the shift is consumed, binding "(" matches.
        let p = press_from_parts(&ch("("), &ch("9"), STD, ModifiersState::SHIFT).unwrap();
        assert_eq!(p, KeyPress::new(Key::Char('('), Modifiers::NONE));
    }

    #[test]
    fn chords_use_the_base_key_and_shift() {
        let sup = ModifiersState::SUPER;
        assert_eq!(
            press(ch("s"), ch("s"), STD, sup).as_deref(),
            Some("super+s")
        );
        assert_eq!(
            press(ch("L"), ch("l"), STD, sup | ModifiersState::SHIFT).as_deref(),
            Some("shift+super+l")
        );
        // Option+W composes a glyph on macOS; the base key is used.
        assert_eq!(
            press(ch("∑"), ch("w"), STD, ModifiersState::ALT | sup).as_deref(),
            Some("alt+super+w")
        );
        // Shift kept for symbols once a chord modifier is down.
        let p = press_from_parts(&ch("{"), &ch("["), STD, sup | ModifiersState::SHIFT).unwrap();
        assert_eq!(p, KeyPress::parse("super+shift+[", Platform::Osx).unwrap());
        // Ctrl+= and Super+Shift+= (zoom).
        let p = press_from_parts(&ch("+"), &ch("="), STD, sup | ModifiersState::SHIFT).unwrap();
        assert_eq!(p, KeyPress::parse("super+shift+=", Platform::Osx).unwrap());
    }

    #[test]
    fn named_keys() {
        let none = ModifiersState::empty();
        let n = |k: NamedKey, m| press(WKey::Named(k), WKey::Named(k), STD, m);
        assert_eq!(n(NamedKey::ArrowLeft, none).as_deref(), Some("left"));
        assert_eq!(
            n(NamedKey::ArrowUp, ModifiersState::SHIFT).as_deref(),
            Some("shift+up")
        );
        assert_eq!(n(NamedKey::Enter, none).as_deref(), Some("enter"));
        assert_eq!(n(NamedKey::Backspace, none).as_deref(), Some("backspace"));
        assert_eq!(
            n(NamedKey::Tab, ModifiersState::SHIFT).as_deref(),
            Some("shift+tab")
        );
        assert_eq!(
            n(NamedKey::F5, ModifiersState::CONTROL).as_deref(),
            Some("ctrl+f5")
        );
        assert_eq!(n(NamedKey::PageDown, none).as_deref(), Some("pagedown"));
        assert_eq!(n(NamedKey::Escape, none).as_deref(), Some("escape"));
        assert_eq!(
            n(
                NamedKey::Space,
                ModifiersState::SUPER | ModifiersState::SHIFT
            )
            .as_deref(),
            Some("shift+super+space")
        );
        // Modifier keys alone have no press.
        assert_eq!(n(NamedKey::Shift, none), None);
        assert_eq!(n(NamedKey::MediaPlay, none), None);
    }

    #[test]
    fn keypad() {
        let none = ModifiersState::empty();
        let pad = KeyLocation::Numpad;
        assert_eq!(
            press(
                WKey::Named(NamedKey::Enter),
                WKey::Named(NamedKey::Enter),
                pad,
                none
            )
            .as_deref(),
            Some("keypad_enter")
        );
        assert_eq!(
            press(ch("5"), ch("5"), pad, none).as_deref(),
            Some("keypad5")
        );
        assert_eq!(
            press(ch("."), ch("."), pad, none).as_deref(),
            Some("keypad_period")
        );
        assert_eq!(
            press(ch("+"), ch("+"), pad, none).as_deref(),
            Some("keypad_plus")
        );
        assert_eq!(
            press(ch("/"), ch("/"), pad, none).as_deref(),
            Some("keypad_divide")
        );
        // The same characters on the main block stay ordinary keys.
        assert_eq!(press(ch("5"), ch("5"), STD, none).as_deref(), Some("5"));
    }

    #[test]
    fn text_insertion_rules() {
        let m = |ctrl, alt, shift, super_| Modifiers {
            ctrl,
            alt,
            shift,
            super_,
        };
        let osx = Platform::Osx;
        let lin = Platform::Linux;
        assert_eq!(
            insertable_text(osx, m(false, true, false, false), "@"),
            Some("@")
        );
        assert_eq!(
            insertable_text(osx, m(false, false, false, true), "c"),
            None
        );
        assert_eq!(
            insertable_text(osx, m(true, false, false, false), "\u{1}"),
            None
        );
        assert_eq!(
            insertable_text(lin, m(true, false, false, false), "c"),
            None
        );
        assert_eq!(
            insertable_text(lin, m(true, true, false, false), "@"),
            Some("@")
        );
        assert_eq!(
            insertable_text(lin, m(false, false, true, false), "A"),
            Some("A")
        );
        assert_eq!(insertable_text(lin, Modifiers::NONE, "\r"), None);
        assert_eq!(insertable_text(lin, Modifiers::NONE, ""), None);
    }
}
