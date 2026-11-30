//! The chord-aware matcher state machine.

use crate::context::ContextQuery;
use crate::key::{Key, KeyPress};
use crate::keymap::{Binding, Keymap};
use serde_json::{Map, Value};

/// Result of feeding one key press to a [`Matcher`].
#[derive(Clone, Debug, PartialEq)]
pub enum Match {
    /// A binding fired. The matcher is back in its initial state.
    Command {
        /// Command name.
        command: String,
        /// Arguments (`Value::Null` if none). For a `<character>` binding,
        /// the typed character is added as `args.character` (an object is
        /// created if needed) unless the binding already sets `character`.
        args: Value,
    },
    /// The press is a prefix of at least one longer binding whose context
    /// holds; the matcher waits for the next key.
    Pending,
    /// Nothing matches. Any pending chord has been abandoned (and the press
    /// that broke it is consumed, not retried as a fresh first key).
    NoMatch,
}

/// Chord state. Create one per window (or per key-event source) and feed it
/// every key press.
///
/// # Ambiguity
///
/// If the sequence typed so far is both a complete binding and the prefix of
/// a longer binding (and both contexts hold) the matcher **waits**: it
/// returns [`Match::Pending`] and the shorter binding does not fire, as in
/// Sublime. If the next key does not extend the chord the matcher resets and
/// returns [`Match::NoMatch`].
///
/// Among complete bindings for the same keys, the last one whose context
/// passes wins.
#[derive(Clone, Debug, Default)]
pub struct Matcher {
    pending: Vec<KeyPress>,
}

/// Whether binding key `b` accepts the press `p` (both normalised).
fn key_matches(b: &KeyPress, p: &KeyPress) -> bool {
    if b.key == Key::AnyChar {
        return matches!(p.key, Key::Char(_) | Key::Space)
            && !p.mods.ctrl
            && !p.mods.alt
            && !p.mods.super_;
    }
    b == p
}

fn typed_char(p: &KeyPress) -> Option<char> {
    match p.key {
        Key::Char(c) if p.mods.shift => Some(c.to_uppercase().next().unwrap_or(c)),
        Key::Char(c) => Some(c),
        Key::Space => Some(' '),
        _ => None,
    }
}

impl Matcher {
    /// A matcher with no pending keys.
    pub fn new() -> Matcher {
        Matcher::default()
    }

    /// Keys of the chord typed so far.
    pub fn pending(&self) -> &[KeyPress] {
        &self.pending
    }

    /// Whether a chord is waiting for its next key.
    pub fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Abandons any pending chord.
    pub fn reset(&mut self) {
        self.pending.clear();
    }

    /// Feeds a key press (normalised first) and evaluates contexts via `ctx`.
    pub fn feed(&mut self, keymap: &Keymap, press: KeyPress, ctx: &dyn ContextQuery) -> Match {
        let mut seq = std::mem::take(&mut self.pending);
        seq.push(press.normalized());
        let mut full: Option<&Binding> = None;
        let mut prefix = false;
        for b in keymap.bindings().iter().rev() {
            if b.keys.len() < seq.len() || !b.keys.iter().zip(&seq).all(|(k, p)| key_matches(k, p))
            {
                continue;
            }
            if b.keys.len() == seq.len() {
                if full.is_none() && b.context_passes(ctx) {
                    full = Some(b);
                }
            } else if !prefix && b.context_passes(ctx) {
                prefix = true;
            }
            if full.is_some() && prefix {
                break;
            }
        }
        if prefix {
            self.pending = seq;
            return Match::Pending;
        }
        match full {
            Some(b) => Match::Command {
                command: b.command.clone(),
                args: command_args(b, &seq),
            },
            None => Match::NoMatch,
        }
    }
}

fn command_args(b: &Binding, seq: &[KeyPress]) -> Value {
    let Some(i) = b.keys.iter().position(|k| k.key == Key::AnyChar) else {
        return b.args.clone();
    };
    let Some(c) = typed_char(&seq[i]) else {
        return b.args.clone();
    };
    let mut map: Map<String, Value> = match &b.args {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    map.entry("character")
        .or_insert_with(|| Value::String(c.to_string()));
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{NoContext, Operator};
    use crate::standard::StandardContext;
    use hl_resources::Platform;
    use serde_json::json;

    const L: Platform = Platform::Linux;

    fn kp(s: &str) -> KeyPress {
        KeyPress::parse(s, L).unwrap()
    }

    fn km(text: &str) -> Keymap {
        let mut k = Keymap::new(L);
        k.extend_from_str(text, "t").unwrap();
        assert!(k.errors().is_empty(), "{:?}", k.errors());
        k
    }

    fn cmd(m: &Match) -> &str {
        match m {
            Match::Command { command, .. } => command,
            other => panic!("not a command: {other:?}"),
        }
    }

    #[test]
    fn chord_completes_and_resets() {
        let k = km(r#"[
            {"keys":["ctrl+k","ctrl+u"],"command":"upper_case"},
            {"keys":["ctrl+k","ctrl+l"],"command":"lower_case"},
            {"keys":["ctrl+u"],"command":"soft_undo"}]"#);
        let mut m = Matcher::new();
        assert_eq!(m.feed(&k, kp("ctrl+k"), &NoContext), Match::Pending);
        assert_eq!(m.pending(), &[kp("ctrl+k")]);
        assert_eq!(cmd(&m.feed(&k, kp("ctrl+u"), &NoContext)), "upper_case");
        assert!(!m.is_pending());
        // After completing, ctrl+u alone is the plain binding again.
        assert_eq!(cmd(&m.feed(&k, kp("ctrl+u"), &NoContext)), "soft_undo");
        // A non-matching second key abandons the chord and is consumed.
        m.feed(&k, kp("ctrl+k"), &NoContext);
        assert_eq!(
            m.feed(&k, kp("ctrl+u"), &NoContext),
            Match::Command {
                command: "upper_case".into(),
                args: Value::Null
            }
        );
        m.feed(&k, kp("ctrl+k"), &NoContext);
        assert_eq!(m.feed(&k, kp("x"), &NoContext), Match::NoMatch);
        assert!(!m.is_pending());
        assert_eq!(cmd(&m.feed(&k, kp("ctrl+u"), &NoContext)), "soft_undo");
        // reset()
        m.feed(&k, kp("ctrl+k"), &NoContext);
        m.reset();
        assert!(!m.is_pending());
    }

    #[test]
    fn three_key_chord() {
        let k = km(r#"[{"keys":["a","b","c"],"command":"abc"}]"#);
        let mut m = Matcher::new();
        assert_eq!(m.feed(&k, kp("a"), &NoContext), Match::Pending);
        assert_eq!(m.feed(&k, kp("b"), &NoContext), Match::Pending);
        assert_eq!(cmd(&m.feed(&k, kp("c"), &NoContext)), "abc");
    }

    #[test]
    fn prefix_ambiguity_waits() {
        let k = km(r#"[
            {"keys":["ctrl+k"],"command":"short"},
            {"keys":["ctrl+k","ctrl+u"],"command":"long"}]"#);
        let mut m = Matcher::new();
        // Both a full binding and a chord prefix: wait.
        assert_eq!(m.feed(&k, kp("ctrl+k"), &NoContext), Match::Pending);
        assert_eq!(cmd(&m.feed(&k, kp("ctrl+u"), &NoContext)), "long");
        // A key that does not continue the chord: the short binding is lost.
        m.feed(&k, kp("ctrl+k"), &NoContext);
        assert_eq!(m.feed(&k, kp("x"), &NoContext), Match::NoMatch);
    }

    #[test]
    fn prefix_with_failing_context_does_not_wait() {
        let k = km(r#"[
            {"keys":["ctrl+k"],"command":"short"},
            {"keys":["ctrl+k","ctrl+u"],"command":"long",
             "context":[{"key":"setting.chords"}]}]"#);
        let mut m = Matcher::new();
        let mut ctx = StandardContext::new();
        assert_eq!(cmd(&m.feed(&k, kp("ctrl+k"), &ctx)), "short");
        ctx.settings.insert("chords".into(), json!(true));
        assert_eq!(m.feed(&k, kp("ctrl+k"), &ctx), Match::Pending);
    }

    #[test]
    fn last_passing_binding_wins() {
        let k = km(r#"[
            {"keys":["escape"],"command":"single_selection"},
            {"keys":["escape"],"command":"hide_panel","context":[{"key":"panel_visible"}]},
            {"keys":["escape"],"command":"hide_overlay","context":[{"key":"overlay_visible"}]}]"#);
        let mut m = Matcher::new();
        let mut ctx = StandardContext::new();
        assert_eq!(cmd(&m.feed(&k, kp("escape"), &ctx)), "single_selection");
        ctx.panel_visible = true;
        assert_eq!(cmd(&m.feed(&k, kp("escape"), &ctx)), "hide_panel");
        ctx.overlay_visible = true;
        assert_eq!(cmd(&m.feed(&k, kp("escape"), &ctx)), "hide_overlay");
        ctx.panel_visible = false;
        assert_eq!(cmd(&m.feed(&k, kp("escape"), &ctx)), "hide_overlay");
    }

    #[test]
    fn unknown_context_key_and_all_conditions() {
        let k = km(r#"[
            {"keys":["a"],"command":"plain"},
            {"keys":["a"],"command":"plugin","context":[{"key":"my_plugin_key"}]},
            {"keys":["b"],"command":"both","context":[{"key":"panel_visible"},{"key":"overlay_visible"}]}]"#);
        let mut m = Matcher::new();
        let mut ctx = StandardContext::new();
        // Unknown key -> binding does not match, falls through to the earlier one.
        assert_eq!(cmd(&m.feed(&k, kp("a"), &ctx)), "plain");
        ctx.panel_visible = true;
        assert_eq!(m.feed(&k, kp("b"), &ctx), Match::NoMatch);
        ctx.overlay_visible = true;
        assert_eq!(cmd(&m.feed(&k, kp("b"), &ctx)), "both");
    }

    #[test]
    fn custom_context_query() {
        struct Plugin;
        impl ContextQuery for Plugin {
            fn query(&self, key: &str, op: Operator, operand: &Value, _: bool) -> Option<bool> {
                (key == "my_plugin_key").then(|| (op == Operator::Equal) && *operand == json!(true))
            }
        }
        let k = km(r#"[{"keys":["a"],"command":"plugin","context":[{"key":"my_plugin_key"}]}]"#);
        assert_eq!(cmd(&Matcher::new().feed(&k, kp("a"), &Plugin)), "plugin");
    }

    #[test]
    fn character_placeholder() {
        let k = km(r#"[
            {"keys":["<character>"],"command":"typed"},
            {"keys":["<character>"],"command":"typed2","args":{"x":1}},
            {"keys":["ctrl+a"],"command":"sel"}]"#);
        let mut m = Matcher::new();
        assert_eq!(
            m.feed(&k, kp("shift+a"), &NoContext),
            Match::Command {
                command: "typed2".into(),
                args: json!({"x":1,"character":"A"})
            }
        );
        assert_eq!(cmd(&m.feed(&k, kp("ctrl+a"), &NoContext)), "sel");
        assert_eq!(cmd(&m.feed(&k, kp("("), &NoContext)), "typed2");
        assert_eq!(m.feed(&k, kp("up"), &NoContext), Match::NoMatch);
        // Not offered by reverse lookup.
        assert!(k.bindings_for("typed", &Value::Null).is_empty());
    }

    #[test]
    fn symbol_shift_is_normalised_on_feed() {
        let k = km(r#"[{"keys":["("],"command":"open_paren"}]"#);
        let press = KeyPress {
            key: Key::Char('('),
            mods: crate::Modifiers {
                shift: true,
                ..Default::default()
            },
        };
        assert_eq!(
            cmd(&Matcher::new().feed(&k, press, &NoContext)),
            "open_paren"
        );
    }
}
