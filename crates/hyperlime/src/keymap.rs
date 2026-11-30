//! A static key table mirroring Sublime Text's well-known default bindings,
//! plus two-key chord state (`primary+K`, then a second key).
//!
//! The table is independent of winit: the app converts events into [`Key`]
//! and [`Mods`]. "Primary" is Cmd on macOS and Ctrl elsewhere.

use serde_json::Value;

/// Host platform, selecting which bindings apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    /// macOS.
    Mac,
    /// Windows, Linux and the rest.
    Other,
}

impl Platform {
    /// The platform this binary runs on.
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Other
        }
    }
}

/// Modifier bit set.
pub type Mods = u8;
/// Shift.
pub const S: Mods = 1;
/// Alt / Option.
pub const A: Mods = 2;
/// Control (the literal key).
pub const C: Mods = 4;
/// Cmd / Super / Windows (the literal key).
pub const M: Mods = 8;
/// Platform primary modifier; only used in the table, resolved on lookup.
const P: Mods = 16;

/// A key, independent of the windowing system. Characters are lower-cased.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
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
    /// Enter / Return.
    Enter,
    /// Tab.
    Tab,
    /// Escape.
    Escape,
    /// A character key (lower-case).
    Char(char),
}

/// What a binding does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Run a view command with JSON arguments.
    Command(&'static str, &'static str),
    /// Tab: indent when a selection spans lines, else insert a tab.
    TabOrIndent,
    /// Save.
    Save,
    /// Close the window.
    Close,
    /// Quit.
    Quit,
    /// Copy to the clipboard.
    Copy,
    /// Cut to the clipboard.
    Cut,
    /// Paste from the clipboard.
    Paste,
    /// Increase font size.
    FontLarger,
    /// Decrease font size.
    FontSmaller,
    /// Reset font size.
    FontReset,
    /// First key of a chord; see [`CHORDS`].
    ChordStart,
}

impl Action {
    /// The JSON arguments of a [`Action::Command`] (`Null` otherwise).
    pub fn args(&self) -> Value {
        match self {
            Action::Command(_, a) if !a.is_empty() => {
                serde_json::from_str(a).unwrap_or(Value::Null)
            }
            _ => Value::Null,
        }
    }
}

#[derive(Clone, Copy)]
enum Plat {
    Any,
    Mac,
    Oth,
}

struct Binding {
    plat: Plat,
    mods: Mods,
    key: Key,
    action: Action,
}

const fn b(plat: Plat, mods: Mods, key: Key, action: Action) -> Binding {
    Binding {
        plat,
        mods,
        key,
        action,
    }
}

const fn cmd(name: &'static str, args: &'static str) -> Action {
    Action::Command(name, args)
}

use Key::*;
use Plat::{Any, Mac, Oth};

const fn ch(c: char) -> Key {
    Char(c)
}

const MV_L: Action = cmd("move", r#"{"by":"characters","forward":false}"#);
const MV_R: Action = cmd("move", r#"{"by":"characters","forward":true}"#);
const MV_L_X: Action = cmd(
    "move",
    r#"{"by":"characters","forward":false,"extend":true}"#,
);
const MV_R_X: Action = cmd(
    "move",
    r#"{"by":"characters","forward":true,"extend":true}"#,
);
const W_L: Action = cmd("move", r#"{"by":"words","forward":false}"#);
const W_R: Action = cmd("move", r#"{"by":"word_ends","forward":true}"#);
const W_L_X: Action = cmd("move", r#"{"by":"words","forward":false,"extend":true}"#);
const W_R_X: Action = cmd("move", r#"{"by":"word_ends","forward":true,"extend":true}"#);
const MV_U: Action = cmd("move", r#"{"by":"lines","forward":false}"#);
const MV_D: Action = cmd("move", r#"{"by":"lines","forward":true}"#);
const MV_U_X: Action = cmd("move", r#"{"by":"lines","forward":false,"extend":true}"#);
const MV_D_X: Action = cmd("move", r#"{"by":"lines","forward":true,"extend":true}"#);
const PG_U: Action = cmd("move", r#"{"by":"pages","forward":false}"#);
const PG_D: Action = cmd("move", r#"{"by":"pages","forward":true}"#);
const PG_U_X: Action = cmd("move", r#"{"by":"pages","forward":false,"extend":true}"#);
const PG_D_X: Action = cmd("move", r#"{"by":"pages","forward":true,"extend":true}"#);
const BOL: Action = cmd("move_to", r#"{"to":"bol"}"#);
const EOL: Action = cmd("move_to", r#"{"to":"eol"}"#);
const BOL_X: Action = cmd("move_to", r#"{"to":"bol","extend":true}"#);
const EOL_X: Action = cmd("move_to", r#"{"to":"eol","extend":true}"#);
const BOF: Action = cmd("move_to", r#"{"to":"bof"}"#);
const EOF: Action = cmd("move_to", r#"{"to":"eof"}"#);
const BOF_X: Action = cmd("move_to", r#"{"to":"bof","extend":true}"#);
const EOF_X: Action = cmd("move_to", r#"{"to":"eof","extend":true}"#);
const TOGGLE_WRAP: Action = cmd("toggle_setting", r#"{"setting":"word_wrap"}"#);
const NL: Action = cmd("insert", r#"{"characters":"\n"}"#);

/// The default bindings.
static BINDINGS: &[Binding] = &[
    // Characters.
    b(Any, 0, Left, MV_L),
    b(Any, S, Left, MV_L_X),
    b(Any, 0, Right, MV_R),
    b(Any, S, Right, MV_R_X),
    // Words: Alt on macOS, Ctrl elsewhere.
    b(Mac, A, Left, W_L),
    b(Mac, A | S, Left, W_L_X),
    b(Mac, A, Right, W_R),
    b(Mac, A | S, Right, W_R_X),
    b(Oth, C, Left, W_L),
    b(Oth, C | S, Left, W_L_X),
    b(Oth, C, Right, W_R),
    b(Oth, C | S, Right, W_R_X),
    // Line ends / buffer ends.
    b(Mac, M, Left, BOL),
    b(Mac, M | S, Left, BOL_X),
    b(Mac, M, Right, EOL),
    b(Mac, M | S, Right, EOL_X),
    b(Mac, M, Up, BOF),
    b(Mac, M | S, Up, BOF_X),
    b(Mac, M, Down, EOF),
    b(Mac, M | S, Down, EOF_X),
    b(Any, 0, Home, BOL),
    b(Any, S, Home, BOL_X),
    b(Any, 0, End, EOL),
    b(Any, S, End, EOL_X),
    b(Any, P, Home, BOF),
    b(Any, P | S, Home, BOF_X),
    b(Any, P, End, EOF),
    b(Any, P | S, End, EOF_X),
    // Lines and pages.
    b(Any, 0, Up, MV_U),
    b(Any, S, Up, MV_U_X),
    b(Any, 0, Down, MV_D),
    b(Any, S, Down, MV_D_X),
    b(Any, 0, PageUp, PG_U),
    b(Any, S, PageUp, PG_U_X),
    b(Any, 0, PageDown, PG_D),
    b(Any, S, PageDown, PG_D_X),
    // Selecting and swapping lines.
    b(Mac, C | S, Up, cmd("select_lines", r#"{"forward":false}"#)),
    b(Mac, C | S, Down, cmd("select_lines", r#"{"forward":true}"#)),
    b(Oth, A | S, Up, cmd("select_lines", r#"{"forward":false}"#)),
    b(Oth, A | S, Down, cmd("select_lines", r#"{"forward":true}"#)),
    b(Mac, C | M, Up, cmd("swap_line_up", "")),
    b(Mac, C | M, Down, cmd("swap_line_down", "")),
    b(Oth, C | S, Up, cmd("swap_line_up", "")),
    b(Oth, C | S, Down, cmd("swap_line_down", "")),
    // Deleting.
    b(Any, 0, Backspace, cmd("left_delete", "")),
    b(Any, S, Backspace, cmd("left_delete", "")),
    b(Any, 0, Delete, cmd("right_delete", "")),
    b(
        Mac,
        A,
        Backspace,
        cmd("delete_word", r#"{"forward":false}"#),
    ),
    b(Mac, A, Delete, cmd("delete_word", r#"{"forward":true}"#)),
    b(
        Oth,
        C,
        Backspace,
        cmd("delete_word", r#"{"forward":false}"#),
    ),
    b(Oth, C, Delete, cmd("delete_word", r#"{"forward":true}"#)),
    b(
        Oth,
        A,
        Backspace,
        cmd("delete_word", r#"{"forward":false}"#),
    ),
    b(Oth, A, Delete, cmd("delete_word", r#"{"forward":true}"#)),
    // Inserting.
    b(Any, 0, Enter, NL),
    b(Any, S, Enter, NL),
    b(Any, 0, Tab, Action::TabOrIndent),
    b(Any, S, Tab, cmd("unindent", "")),
    b(Any, 0, Escape, cmd("single_selection", "")),
    // Selection.
    b(Any, P, ch('a'), cmd("select_all", "")),
    b(Any, P, ch('d'), cmd("find_under_expand", "")),
    b(Any, P, ch('l'), cmd("expand_selection", r#"{"to":"line"}"#)),
    b(Any, P | S, ch('l'), cmd("split_selection_into_lines", "")),
    // History.
    b(Any, P, ch('z'), cmd("undo", "")),
    b(Any, P | S, ch('z'), cmd("redo", "")),
    b(Oth, C, ch('y'), cmd("redo", "")),
    b(Any, P, ch('u'), cmd("soft_undo", "")),
    b(Any, P | S, ch('u'), cmd("soft_redo", "")),
    // Clipboard.
    b(Any, P, ch('c'), Action::Copy),
    b(Any, P, ch('x'), Action::Cut),
    b(Any, P, ch('v'), Action::Paste),
    // Editing.
    b(Any, P, ch(']'), cmd("indent", "")),
    b(Any, P, ch('['), cmd("unindent", "")),
    b(Any, P | S, ch('d'), cmd("duplicate_line", "")),
    b(Any, P, ch('j'), cmd("join_lines", "")),
    b(Any, P, ch('k'), Action::ChordStart),
    // Word wrap. Our own choice (not Sublime's default): Alt+Cmd+W on macOS,
    // Alt+Shift+W elsewhere.
    b(Mac, A | M, ch('w'), TOGGLE_WRAP),
    b(Oth, A | S, ch('w'), TOGGLE_WRAP),
    // App.
    b(Any, P, ch('s'), Action::Save),
    b(Any, P, ch('w'), Action::Close),
    b(Any, P, ch('q'), Action::Quit),
    b(Any, P, ch('='), Action::FontLarger),
    b(Any, P | S, ch('='), Action::FontLarger),
    b(Any, P, ch('+'), Action::FontLarger),
    b(Any, P | S, ch('+'), Action::FontLarger),
    b(Any, P, ch('-'), Action::FontSmaller),
    b(Any, P, ch('0'), Action::FontReset),
];

/// Second keys after the `primary+K` chord start.
static CHORDS: &[Binding] = &[
    b(Any, P, ch('u'), cmd("upper_case", "")),
    b(Any, P, ch('l'), cmd("lower_case", "")),
];

/// Result of [`Keymap::lookup`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// A binding matched.
    Action(Action),
    /// A chord started; the next key completes or cancels it.
    Pending,
    /// No binding. If a chord was pending it is cancelled.
    Miss,
}

/// Keymap with chord state.
#[derive(Clone, Copy, Debug)]
pub struct Keymap {
    platform: Platform,
    chord: bool,
}

impl Keymap {
    /// A keymap for `platform`.
    pub fn new(platform: Platform) -> Self {
        Self {
            platform,
            chord: false,
        }
    }

    /// The platform.
    pub fn platform(&self) -> Platform {
        self.platform
    }

    #[cfg(test)]
    /// Whether a chord is waiting for its second key.
    pub fn chord_pending(&self) -> bool {
        self.chord
    }

    /// Look up a key press, updating chord state.
    pub fn lookup(&mut self, key: Key, mods: Mods) -> Lookup {
        let table = if self.chord { CHORDS } else { BINDINGS };
        self.chord = false;
        for bd in table {
            let plat_ok = matches!(
                (bd.plat, self.platform),
                (Any, _) | (Mac, Platform::Mac) | (Oth, Platform::Other)
            );
            if plat_ok && bd.key == key && self.resolve(bd.mods) == mods {
                if bd.action == Action::ChordStart {
                    self.chord = true;
                    return Lookup::Pending;
                }
                return Lookup::Action(bd.action);
            }
        }
        Lookup::Miss
    }

    fn resolve(&self, m: Mods) -> Mods {
        if m & P == 0 {
            return m;
        }
        let primary = match self.platform {
            Platform::Mac => M,
            Platform::Other => C,
        };
        (m & !P) | primary
    }

    /// Text to insert for an unbound key press, if any. Text is not inserted
    /// while the primary modifier (or macOS Ctrl) is held; Ctrl+Alt
    /// (AltGr on Windows) and macOS Alt still produce text.
    pub fn insertable_text<'a>(&self, mods: Mods, text: &'a str) -> Option<&'a str> {
        let blocked = match self.platform {
            Platform::Mac => mods & (M | C) != 0,
            Platform::Other => mods & M != 0 || (mods & C != 0 && mods & A == 0),
        };
        if blocked || text.is_empty() || text.chars().any(char::is_control) {
            None
        } else {
            Some(text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(km: &mut Keymap, k: Key, m: Mods) -> Option<Action> {
        match km.lookup(k, m) {
            Lookup::Action(a) => Some(a),
            _ => None,
        }
    }

    #[test]
    fn primary_resolves_per_platform() {
        let mut mac = Keymap::new(Platform::Mac);
        let mut oth = Keymap::new(Platform::Other);
        assert_eq!(act(&mut mac, ch('s'), M), Some(Action::Save));
        assert_eq!(act(&mut mac, ch('s'), C), None);
        assert_eq!(act(&mut oth, ch('s'), C), Some(Action::Save));
        assert_eq!(act(&mut oth, ch('s'), M), None);
    }

    #[test]
    fn word_motion_modifiers() {
        let mut mac = Keymap::new(Platform::Mac);
        let mut oth = Keymap::new(Platform::Other);
        let a = act(&mut mac, Left, A).unwrap();
        assert_eq!(a.args()["by"], "words");
        assert!(act(&mut mac, Left, C).is_none());
        assert_eq!(act(&mut oth, Left, C).unwrap().args()["by"], "words");
        assert_eq!(act(&mut mac, Left, M).unwrap().args()["to"], "bol");
        assert_eq!(act(&mut mac, Down, M | S).unwrap().args()["to"], "eof");
    }

    #[test]
    fn line_commands_differ_by_platform() {
        let mut mac = Keymap::new(Platform::Mac);
        let mut oth = Keymap::new(Platform::Other);
        assert_eq!(
            act(&mut mac, Up, C | S),
            Some(cmd("select_lines", r#"{"forward":false}"#))
        );
        assert_eq!(act(&mut mac, Up, C | M), Some(cmd("swap_line_up", "")));
        assert_eq!(act(&mut oth, Up, A | S).unwrap().args()["forward"], false);
        assert_eq!(act(&mut oth, Down, C | S), Some(cmd("swap_line_down", "")));
    }

    #[test]
    fn chords() {
        let mut km = Keymap::new(Platform::Mac);
        assert_eq!(km.lookup(ch('k'), M), Lookup::Pending);
        assert!(km.chord_pending());
        assert_eq!(act(&mut km, ch('u'), M), Some(cmd("upper_case", "")));
        assert!(!km.chord_pending());
        km.lookup(ch('k'), M);
        assert_eq!(act(&mut km, ch('l'), M), Some(cmd("lower_case", "")));
        // Non-chord key cancels.
        km.lookup(ch('k'), M);
        assert_eq!(km.lookup(ch('x'), M), Lookup::Miss);
        assert_eq!(act(&mut km, ch('u'), M), Some(cmd("soft_undo", "")));
    }

    #[test]
    fn word_wrap_binding() {
        let mut mac = Keymap::new(Platform::Mac);
        let mut oth = Keymap::new(Platform::Other);
        assert_eq!(act(&mut mac, ch('w'), A | M), Some(TOGGLE_WRAP));
        assert_eq!(act(&mut oth, ch('w'), A | S), Some(TOGGLE_WRAP));
        assert_eq!(act(&mut mac, ch('w'), M), Some(Action::Close));
        assert_eq!(TOGGLE_WRAP.args()["setting"], "word_wrap");
    }

    #[test]
    fn args_parse() {
        assert_eq!(NL.args()["characters"], "\n");
        assert_eq!(cmd("undo", "").args(), Value::Null);
    }

    #[test]
    fn text_rules() {
        let mac = Keymap::new(Platform::Mac);
        let oth = Keymap::new(Platform::Other);
        assert_eq!(mac.insertable_text(A, "@"), Some("@"));
        assert_eq!(mac.insertable_text(M, "c"), None);
        assert_eq!(mac.insertable_text(C, "\u{1}"), None);
        assert_eq!(oth.insertable_text(C, "c"), None);
        assert_eq!(oth.insertable_text(C | A, "@"), Some("@"));
        assert_eq!(oth.insertable_text(S, "A"), Some("A"));
        assert_eq!(oth.insertable_text(0, "\r"), None);
    }

    #[test]
    fn unbound_is_miss() {
        let mut km = Keymap::new(Platform::Other);
        assert_eq!(km.lookup(ch('q'), 0), Lookup::Miss);
    }
}
