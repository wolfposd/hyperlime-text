//! Keys, modifiers and key presses, plus Sublime's key-string syntax.
//!
//! # Normalisation
//!
//! Every [`KeyPress`] built through [`KeyPress::new`], [`KeyPress::parse`] or
//! [`Matcher::feed`](crate::Matcher::feed) is normalised so that equal
//! physical gestures compare equal:
//!
//! * Letters are lower-case in [`Key::Char`]. An upper-case letter implies
//!   `shift`: `"super+L"` is the same as `"super+shift+l"`, and a bare `"L"`
//!   is `shift+l`.
//! * For a character that is neither a letter nor a digit (`(`, `"`, `]`, ...)
//!   `shift` is dropped when none of `ctrl`, `alt` or `super` is held: the
//!   shift was consumed producing the character. So the binding `"("` matches
//!   the press `(` however the keyboard layout produced it. With `ctrl`,
//!   `alt` or `super` held, `shift` is kept (`"ctrl+shift+["` is distinct
//!   from `"ctrl+["`).
//! * A literal space character is [`Key::Space`].
//! * `primary` resolves to `super` on macOS and `ctrl` elsewhere when parsed.

use hl_resources::Platform;
use std::fmt;

/// A key, independent of any windowing system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// Cursor up.
    Up,
    /// Cursor down.
    Down,
    /// Cursor left.
    Left,
    /// Cursor right.
    Right,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Backspace.
    Backspace,
    /// Forward delete.
    Delete,
    /// Enter / Return on the main keyboard.
    Enter,
    /// Tab.
    Tab,
    /// Escape.
    Escape,
    /// Space bar.
    Space,
    /// Insert.
    Insert,
    /// Function key `F1`..=`F20`.
    F(u8),
    /// Keypad digit `0`..=`9`.
    KeypadDigit(u8),
    /// Keypad `.`.
    KeypadPeriod,
    /// Keypad `/`.
    KeypadDivide,
    /// Keypad `*`.
    KeypadMultiply,
    /// Keypad `-`.
    KeypadMinus,
    /// Keypad `+`.
    KeypadPlus,
    /// Keypad Enter.
    KeypadEnter,
    /// Pause.
    Pause,
    /// Break (Ctrl+Pause).
    Break,
    /// Print screen.
    PrintScreen,
    /// Context-menu key.
    ContextMenu,
    /// Clear (keypad 5 without NumLock, or the Clear key).
    Clear,
    /// Browser back.
    BrowserBack,
    /// Browser forward.
    BrowserForward,
    /// Browser refresh.
    BrowserRefresh,
    /// Browser stop.
    BrowserStop,
    /// Browser search.
    BrowserSearch,
    /// Browser home.
    BrowserHome,
    /// A character key. Letters are lower-case; see the module docs.
    Char(char),
    /// The `<character>` placeholder: matches any typed character. Only valid
    /// in bindings, never in an incoming press.
    AnyChar,
}

/// Keys with a fixed Sublime name (the canonical name comes first).
const NAMED: &[(&str, Key)] = &[
    ("up", Key::Up),
    ("down", Key::Down),
    ("left", Key::Left),
    ("right", Key::Right),
    ("home", Key::Home),
    ("end", Key::End),
    ("pageup", Key::PageUp),
    ("pagedown", Key::PageDown),
    ("backspace", Key::Backspace),
    ("delete", Key::Delete),
    ("enter", Key::Enter),
    ("tab", Key::Tab),
    ("escape", Key::Escape),
    ("space", Key::Space),
    ("insert", Key::Insert),
    ("keypad_period", Key::KeypadPeriod),
    ("keypad_divide", Key::KeypadDivide),
    ("keypad_multiply", Key::KeypadMultiply),
    ("keypad_minus", Key::KeypadMinus),
    ("keypad_plus", Key::KeypadPlus),
    ("keypad_enter", Key::KeypadEnter),
    ("pause", Key::Pause),
    ("break", Key::Break),
    ("print_screen", Key::PrintScreen),
    ("context_menu", Key::ContextMenu),
    ("clear", Key::Clear),
    ("browser_back", Key::BrowserBack),
    ("browser_forward", Key::BrowserForward),
    ("browser_refresh", Key::BrowserRefresh),
    ("browser_stop", Key::BrowserStop),
    ("browser_search", Key::BrowserSearch),
    ("browser_home", Key::BrowserHome),
    // Names for characters that are awkward to write literally.
    ("plus", Key::Char('+')),
    ("minus", Key::Char('-')),
    ("equals", Key::Char('=')),
    ("forward_slash", Key::Char('/')),
    ("backquote", Key::Char('`')),
    ("backslash", Key::Char('\\')),
    ("comma", Key::Char(',')),
    ("period", Key::Char('.')),
    ("semicolon", Key::Char(';')),
    ("quote", Key::Char('\'')),
    ("left_bracket", Key::Char('[')),
    ("right_bracket", Key::Char(']')),
    // Aliases (never produced when formatting).
    ("return", Key::Enter),
    ("esc", Key::Escape),
    ("del", Key::Delete),
    ("page_up", Key::PageUp),
    ("page_down", Key::PageDown),
    ("pgup", Key::PageUp),
    ("pgdn", Key::PageDown),
    ("ins", Key::Insert),
    ("print", Key::PrintScreen),
    ("printscreen", Key::PrintScreen),
    ("contextmenu", Key::ContextMenu),
    ("slash", Key::Char('/')),
];

impl Key {
    /// Parses a single key token such as `"l"`, `"tab"`, `"f3"`,
    /// `"keypad5"`, `"("` or `"<character>"`. Single characters are
    /// literal; longer tokens are case-insensitive names.
    pub fn parse(token: &str) -> Result<Key, String> {
        let mut chars = token.chars();
        let Some(first) = chars.next() else {
            return Err("empty key".into());
        };
        if chars.next().is_none() {
            return Ok(Key::Char(first));
        }
        if token == "<character>" {
            return Ok(Key::AnyChar);
        }
        let lower = token.to_ascii_lowercase();
        if let Some(&(_, k)) = NAMED.iter().find(|(n, _)| *n == lower) {
            return Ok(k);
        }
        if let Some(n) = lower.strip_prefix('f').and_then(|d| d.parse::<u8>().ok()) {
            if (1..=20).contains(&n) && lower[1..].bytes().all(|b| b.is_ascii_digit()) {
                return Ok(Key::F(n));
            }
        }
        if let Some(d) = lower.strip_prefix("keypad") {
            if let [b @ b'0'..=b'9'] = d.as_bytes() {
                return Ok(Key::KeypadDigit(b - b'0'));
            }
        }
        Err(format!("unknown key name `{token}`"))
    }

    /// The canonical Sublime name for this key (what [`Key::parse`] reads).
    pub fn name(&self) -> String {
        match *self {
            Key::F(n) => format!("f{n}"),
            Key::KeypadDigit(d) => format!("keypad{d}"),
            Key::AnyChar => "<character>".into(),
            Key::Char(c) => match c {
                '+' => "plus".into(),
                ' ' => "space".into(),
                c => c.to_string(),
            },
            k => NAMED
                .iter()
                .find(|(_, nk)| *nk == k)
                .map(|(n, _)| (*n).to_owned())
                .unwrap_or_default(),
        }
    }
}

/// Modifier keys. `primary` does not exist here: it is resolved at parse
/// time (super on macOS, ctrl elsewhere).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    /// Control.
    pub ctrl: bool,
    /// Alt / Option.
    pub alt: bool,
    /// Shift.
    pub shift: bool,
    /// Command on macOS, Windows key elsewhere.
    pub super_: bool,
}

impl Modifiers {
    /// No modifiers.
    pub const NONE: Modifiers = Modifiers {
        ctrl: false,
        alt: false,
        shift: false,
        super_: false,
    };

    /// Whether no modifier is held.
    pub fn is_empty(&self) -> bool {
        *self == Modifiers::NONE
    }
}

/// A position-carrying error from parsing a key string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyParseError {
    /// 0-based character offset of the offending token in the input.
    pub position: usize,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for KeyParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at character {})", self.message, self.position)
    }
}

impl std::error::Error for KeyParseError {}

/// One key press: a key with modifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyPress {
    /// The key.
    pub key: Key,
    /// Modifiers held.
    pub mods: Modifiers,
}

impl KeyPress {
    /// Builds a normalised press (see the module docs).
    pub fn new(key: Key, mods: Modifiers) -> KeyPress {
        KeyPress { key, mods }.normalized()
    }

    /// Applies the normalisation rules from the module docs.
    #[must_use]
    pub fn normalized(self) -> KeyPress {
        let KeyPress { mut key, mut mods } = self;
        if let Key::Char(c) = key {
            if c == ' ' {
                key = Key::Space;
            } else if c.is_uppercase() {
                let mut lower = c.to_lowercase();
                if let (Some(l), None) = (lower.next(), lower.next()) {
                    key = Key::Char(l);
                    mods.shift = true;
                }
            } else if !c.is_alphanumeric() && !mods.ctrl && !mods.alt && !mods.super_ {
                mods.shift = false;
            }
        }
        KeyPress { key, mods }
    }

    /// Parses one Sublime key string such as `"super+shift+l"`,
    /// `"primary+d"`, `"alt+f3"`, `"keypad_enter"`, `"("` or `"ctrl++"`.
    /// `primary` resolves according to `platform`.
    pub fn parse(s: &str, platform: Platform) -> Result<KeyPress, KeyParseError> {
        let err = |position: usize, message: &str| KeyParseError {
            position,
            message: message.to_owned(),
        };
        if s.is_empty() {
            return Err(err(0, "empty key string"));
        }
        let chars: Vec<char> = s.chars().collect();
        // Locate the key token: after the last `+`, except that a trailing
        // `+` (alone or as `...++`) is the literal plus key.
        let (mods_end, key_start) = if chars.len() == 1 {
            (0, 0)
        } else if chars[chars.len() - 1] == '+' {
            if chars[chars.len() - 2] != '+' {
                return Err(err(chars.len() - 1, "trailing `+` without a key"));
            }
            (chars.len() - 2, chars.len() - 1)
        } else {
            match chars.iter().rposition(|&c| c == '+') {
                Some(i) => (i, i + 1),
                None => (0, 0),
            }
        };
        let mut mods = Modifiers::NONE;
        let mut pos = 0;
        let mod_str: String = chars[..mods_end].iter().collect();
        if key_start > 0 {
            for tok in mod_str.split('+') {
                let tlen = tok.chars().count();
                let t = tok.to_ascii_lowercase();
                let slot = match t.as_str() {
                    "ctrl" | "control" => &mut mods.ctrl,
                    "alt" | "option" | "opt" => &mut mods.alt,
                    "shift" => &mut mods.shift,
                    "super" | "cmd" | "command" | "win" | "windows" | "meta" => &mut mods.super_,
                    "primary" => match platform {
                        Platform::Osx => &mut mods.super_,
                        _ => &mut mods.ctrl,
                    },
                    "" => return Err(err(pos, "empty modifier")),
                    _ => return Err(err(pos, &format!("unknown modifier `{tok}`"))),
                };
                *slot = true;
                pos += tlen + 1;
            }
        }
        let key_tok: String = chars[key_start..].iter().collect();
        let key = Key::parse(&key_tok).map_err(|m| err(key_start, &m))?;
        if key == Key::AnyChar && !mods.is_empty() {
            return Err(err(key_start, "`<character>` cannot have modifiers"));
        }
        Ok(KeyPress::new(key, mods))
    }

    /// The canonical Sublime string, e.g. `"ctrl+shift+l"`. Re-parsing it
    /// yields an equal press.
    pub fn to_sublime_string(&self) -> String {
        let mut s = String::new();
        for (on, n) in [
            (self.mods.ctrl, "ctrl"),
            (self.mods.alt, "alt"),
            (self.mods.shift, "shift"),
            (self.mods.super_, "super"),
        ] {
            if on {
                s.push_str(n);
                s.push('+');
            }
        }
        s.push_str(&self.key.name());
        s
    }

    /// Human-readable text for menus and palettes: `"⇧⌘L"` on macOS (Apple's
    /// standard order ⌃⌥⇧⌘),
    /// `"Ctrl+Shift+L"` elsewhere (`Win+` / `Super+` for the super key on
    /// Windows / Linux).
    pub fn display(&self, platform: Platform) -> String {
        let m = self.mods;
        if platform == Platform::Osx {
            let mut s = String::new();
            if m.ctrl {
                s.push('⌃');
            }
            if m.alt {
                s.push('⌥');
            }
            if m.shift {
                s.push('⇧');
            }
            if m.super_ {
                s.push('⌘');
            }
            s.push_str(&display_key(self.key, true));
            s
        } else {
            let mut parts: Vec<String> = Vec::new();
            if m.ctrl {
                parts.push("Ctrl".into());
            }
            if m.alt {
                parts.push("Alt".into());
            }
            if m.shift {
                parts.push("Shift".into());
            }
            if m.super_ {
                parts.push(
                    if platform == Platform::Windows {
                        "Win"
                    } else {
                        "Super"
                    }
                    .into(),
                );
            }
            parts.push(display_key(self.key, false));
            parts.join("+")
        }
    }
}

impl fmt::Display for KeyPress {
    /// Formats as the canonical Sublime string.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_sublime_string())
    }
}

/// Formats a chord: `"⌘K ⌘U"` on macOS, `"Ctrl+K, Ctrl+U"` elsewhere.
pub fn display_chord(keys: &[KeyPress], platform: Platform) -> String {
    let sep = if platform == Platform::Osx { " " } else { ", " };
    keys.iter()
        .map(|k| k.display(platform))
        .collect::<Vec<_>>()
        .join(sep)
}

fn display_key(key: Key, mac: bool) -> String {
    let s = |m: &str, o: &str| if mac { m } else { o }.to_owned();
    match key {
        Key::Up => s("↑", "Up"),
        Key::Down => s("↓", "Down"),
        Key::Left => s("←", "Left"),
        Key::Right => s("→", "Right"),
        Key::Home => s("↖", "Home"),
        Key::End => s("↘", "End"),
        Key::PageUp => s("⇞", "PageUp"),
        Key::PageDown => s("⇟", "PageDown"),
        Key::Backspace => s("⌫", "Backspace"),
        Key::Delete => s("⌦", "Delete"),
        Key::Enter => s("↩", "Enter"),
        Key::Tab => s("⇥", "Tab"),
        Key::Escape => s("⎋", "Esc"),
        Key::Space => "Space".into(),
        Key::Insert => "Insert".into(),
        Key::F(n) => format!("F{n}"),
        Key::KeypadDigit(d) => format!("Num {d}"),
        Key::KeypadPeriod => "Num .".into(),
        Key::KeypadDivide => "Num /".into(),
        Key::KeypadMultiply => "Num *".into(),
        Key::KeypadMinus => "Num -".into(),
        Key::KeypadPlus => "Num +".into(),
        Key::KeypadEnter => s("⌤", "Num Enter"),
        Key::Pause => "Pause".into(),
        Key::Break => "Break".into(),
        Key::PrintScreen => "PrintScreen".into(),
        Key::ContextMenu => "Menu".into(),
        Key::Clear => "Clear".into(),
        Key::BrowserBack => "Browser Back".into(),
        Key::BrowserForward => "Browser Forward".into(),
        Key::BrowserRefresh => "Browser Refresh".into(),
        Key::BrowserStop => "Browser Stop".into(),
        Key::BrowserSearch => "Browser Search".into(),
        Key::BrowserHome => "Browser Home".into(),
        Key::Char(c) => c.to_uppercase().collect(),
        Key::AnyChar => "<character>".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: Platform = Platform::Linux;
    const M: Platform = Platform::Osx;

    fn kp(s: &str) -> KeyPress {
        KeyPress::parse(s, L).unwrap()
    }

    fn mods(c: bool, a: bool, s: bool, u: bool) -> Modifiers {
        Modifiers {
            ctrl: c,
            alt: a,
            shift: s,
            super_: u,
        }
    }

    #[test]
    fn parses_modifier_combinations() {
        assert_eq!(
            kp("super+shift+l"),
            KeyPress::new(Key::Char('l'), mods(false, false, true, true))
        );
        assert_eq!(kp("ctrl+k").mods, mods(true, false, false, false));
        assert_eq!(
            kp("alt+f3"),
            KeyPress::new(Key::F(3), mods(false, true, false, false))
        );
        assert_eq!(
            kp("ctrl+alt+shift+super+up").mods,
            mods(true, true, true, true)
        );
    }

    #[test]
    fn primary_alias_depends_on_platform() {
        assert_eq!(
            KeyPress::parse("primary+d", M).unwrap().mods,
            mods(false, false, false, true)
        );
        assert_eq!(
            KeyPress::parse("primary+d", L).unwrap().mods,
            mods(true, false, false, false)
        );
        assert!(
            KeyPress::parse("primary+d", Platform::Windows)
                .unwrap()
                .mods
                .ctrl
        );
    }

    #[test]
    fn named_keys() {
        for (s, k) in [
            ("tab", Key::Tab),
            ("space", Key::Space),
            ("forward_slash", Key::Char('/')),
            ("backquote", Key::Char('`')),
            ("plus", Key::Char('+')),
            ("minus", Key::Char('-')),
            ("equals", Key::Char('=')),
            ("keypad_enter", Key::KeypadEnter),
            ("keypad0", Key::KeypadDigit(0)),
            ("keypad9", Key::KeypadDigit(9)),
            ("keypad_plus", Key::KeypadPlus),
            ("pageup", Key::PageUp),
            ("PageDown", Key::PageDown),
            ("f20", Key::F(20)),
            ("f1", Key::F(1)),
            ("escape", Key::Escape),
            ("insert", Key::Insert),
            ("<character>", Key::AnyChar),
        ] {
            assert_eq!(kp(s).key, k, "{s}");
        }
    }

    #[test]
    fn literal_characters() {
        assert_eq!(kp("(").key, Key::Char('('));
        assert_eq!(kp("]").key, Key::Char(']'));
        assert_eq!(kp("'").key, Key::Char('\''));
        assert_eq!(kp("\"").key, Key::Char('"'));
        assert_eq!(
            kp("ctrl+]"),
            KeyPress::new(Key::Char(']'), mods(true, false, false, false))
        );
        assert_eq!(kp("ctrl++").key, Key::Char('+'));
        assert_eq!(kp("+").key, Key::Char('+'));
        assert_eq!(kp(" ").key, Key::Space);
    }

    #[test]
    fn case_and_shift_normalisation() {
        assert_eq!(kp("super+L"), kp("super+shift+l"));
        assert_eq!(kp("L"), kp("shift+l"));
        // Shift is consumed producing a symbol.
        assert_eq!(kp("shift+("), kp("("));
        assert_eq!(
            KeyPress::new(Key::Char('('), mods(false, false, true, false)),
            kp("(")
        );
        // ...but kept alongside ctrl/alt/super and for digits.
        assert_ne!(kp("ctrl+shift+["), kp("ctrl+["));
        assert_ne!(kp("shift+1"), kp("1"));
    }

    #[test]
    fn errors_carry_positions() {
        let e = KeyPress::parse("ctrl+bogus", L).unwrap_err();
        assert_eq!(e.position, 5);
        let e = KeyPress::parse("ctrl+blah+x", L).unwrap_err();
        assert_eq!(e.position, 5);
        assert!(e.message.contains("modifier"));
        let e = KeyPress::parse("ctrl+", L).unwrap_err();
        assert_eq!(e.position, 4);
        assert_eq!(KeyPress::parse("", L).unwrap_err().position, 0);
        let e = KeyPress::parse("ctrl++shift+a", L).unwrap_err();
        assert!(e.position > 0);
        assert!(KeyPress::parse("f21", L).is_err());
        assert!(KeyPress::parse("keypad10", L).is_err());
        assert!(KeyPress::parse("ctrl+<character>", L).is_err());
        assert!(KeyPress::parse("super+ctrl+", L).is_err());
    }

    #[test]
    fn round_trips_through_canonical_string() {
        for s in [
            "ctrl+shift+l",
            "super+plus",
            "alt+f3",
            "super+alt+]",
            "ctrl+space",
            "(",
            "keypad7",
        ] {
            let k = kp(s);
            assert_eq!(
                KeyPress::parse(&k.to_sublime_string(), L).unwrap(),
                k,
                "{s}"
            );
        }
        assert_eq!(kp("shift+super+l").to_string(), "shift+super+l");
    }

    #[test]
    fn display_strings() {
        assert_eq!(kp("super+shift+l").display(M), "⇧⌘L");
        assert_eq!(kp("ctrl+shift+l").display(L), "Ctrl+Shift+L");
        assert_eq!(kp("ctrl+alt+up").display(M), "⌃⌥↑");
        assert_eq!(kp("alt+f3").display(Platform::Windows), "Alt+F3");
        assert_eq!(kp("super+l").display(Platform::Windows), "Win+L");
        assert_eq!(kp("super+l").display(L), "Super+L");
        assert_eq!(kp("ctrl+enter").display(L), "Ctrl+Enter");
        assert_eq!(kp("super+backspace").display(M), "⌘⌫");
        assert_eq!(kp("ctrl+/").display(L), "Ctrl+/");
        assert_eq!(
            display_chord(&[kp("ctrl+k"), kp("ctrl+u")], L),
            "Ctrl+K, Ctrl+U"
        );
        assert_eq!(display_chord(&[kp("super+k"), kp("super+u")], M), "⌘K ⌘U");
    }
}
