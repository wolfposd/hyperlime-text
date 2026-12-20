//! The minihtml CSS subset: stylesheet parsing, selector matching, the
//! cascade, CSS variables (`--name` / `var(--name)`) and computed styles.
//!
//! Supported selectors: tag names, `.class`, `#id`, `*` and the descendant
//! combinator (whitespace). Pseudo-classes/elements are ignored (the part
//! before `:` matches). Specificity is `(ids, classes, tags)`; later rules
//! win ties, and `style=""` beats everything.

use std::collections::HashMap;

use hl_style::Rgba;

use crate::html::{Element, Node};

/// `display` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    /// A block box.
    Block,
    /// Inline content.
    Inline,
    /// An inline-level block box.
    InlineBlock,
    /// Not rendered (nor are its children).
    None,
}

/// A fully resolved style for one element.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    /// `display`.
    pub display: Display,
    /// `color`.
    pub color: Rgba,
    /// `background-color` (`None` = transparent).
    pub background: Option<Rgba>,
    /// `margin` (top, right, bottom, left).
    pub margin: [f32; 4],
    /// `padding` (top, right, bottom, left).
    pub padding: [f32; 4],
    /// `border-*-width` per side.
    pub border_width: [f32; 4],
    /// `border-*-style` per side (only `solid` draws).
    pub border_solid: [bool; 4],
    /// `border-*-color` per side.
    pub border_color: [Option<Rgba>; 4],
    /// `border-radius` (all corners).
    pub border_radius: f32,
    /// `font-size` in px.
    pub font_size: f32,
    /// Monospace font (`font-family`).
    pub mono: bool,
    /// `font-weight: bold`.
    pub bold: bool,
    /// `font-style: italic`.
    pub italic: bool,
    /// `text-decoration: underline`.
    pub underline: bool,
    /// `line-height` in px (`None` = the measurer's natural height).
    pub line_height: Option<f32>,
    /// `width` of the content box.
    pub width: Option<f32>,
    /// `height` of the content box.
    pub height: Option<f32>,
    /// `[width, height]` were given in absolute units (`px`, `pt`, a bare
    /// number) rather than relative ones (`em`, `rem`, `%`): an `<img>`
    /// scales those by the display scale, like its intrinsic size.
    pub size_abs: [bool; 2],
    /// `max-width` of the content box.
    pub max_width: Option<f32>,
    /// `white-space: pre` (preserve newlines/spaces).
    pub pre: bool,
    /// Whether inline text wraps at the box edge (`pre`/`nowrap`: no).
    pub wrap: bool,
}

impl Style {
    /// The style of the virtual root (the caller's font size and the
    /// `--foreground` variable).
    pub fn root(font_size: f32, foreground: Rgba) -> Style {
        Style {
            display: Display::Block,
            color: foreground,
            font_size,
            wrap: true,
            ..Style::blank()
        }
    }

    fn blank() -> Style {
        Style {
            display: Display::Inline,
            color: Rgba::BLACK,
            background: None,
            margin: [0.0; 4],
            padding: [0.0; 4],
            border_width: [0.0; 4],
            border_solid: [false; 4],
            border_color: [None; 4],
            border_radius: 0.0,
            font_size: 14.0,
            mono: false,
            bold: false,
            italic: false,
            underline: false,
            line_height: None,
            width: None,
            height: None,
            size_abs: [false; 2],
            max_width: None,
            pre: false,
            wrap: true,
        }
    }

    /// The inheritable subset of `self`, with box properties reset.
    pub fn inherit(&self) -> Style {
        Style {
            display: Display::Inline,
            background: None,
            margin: [0.0; 4],
            padding: [0.0; 4],
            border_width: [0.0; 4],
            border_solid: [false; 4],
            border_color: [None; 4],
            border_radius: 0.0,
            width: None,
            height: None,
            size_abs: [false; 2],
            max_width: None,
            ..self.clone()
        }
    }
}

// ---- selectors ---------------------------------------------------------------

/// One compound selector (`tag.class#id`).
#[derive(Clone, Debug, PartialEq)]
pub struct Compound {
    tag: Option<String>,
    classes: Vec<String>,
    id: Option<String>,
}

/// A selector: compound selectors joined by the descendant combinator.
#[derive(Clone, Debug, PartialEq)]
pub struct Selector {
    parts: Vec<Compound>,
}

impl Selector {
    /// Parses one selector (no commas); `None` when unparseable.
    pub fn parse(s: &str) -> Option<Selector> {
        let mut parts = Vec::new();
        for tok in split_ws_top(s) {
            let tok = tok.trim();
            if tok.is_empty() || tok == ">" || tok == "+" || tok == "~" {
                // Child/sibling combinators are treated as descendant.
                continue;
            }
            // Ignore pseudo-classes/elements: match on the part before ':'.
            let tok = tok.split(':').next().unwrap_or(tok);
            if tok.is_empty() {
                continue;
            }
            let mut c = Compound {
                tag: None,
                classes: Vec::new(),
                id: None,
            };
            let mut rest = tok;
            while !rest.is_empty() {
                if let Some(r) = rest.strip_prefix('.') {
                    let name: String = r.chars().take_while(|c| *c != '.' && *c != '#').collect();
                    if !name.is_empty() {
                        c.classes.push(name.to_ascii_lowercase());
                    }
                    rest = &r[name.len()..];
                } else if let Some(r) = rest.strip_prefix('#') {
                    let name: String = r.chars().take_while(|c| *c != '.' && *c != '#').collect();
                    if !name.is_empty() {
                        c.id = Some(name.to_ascii_lowercase());
                    }
                    rest = &r[name.len()..];
                } else {
                    let name: String = rest
                        .chars()
                        .take_while(|c| *c != '.' && *c != '#')
                        .collect();
                    if name == "*" {
                        c.tag = None;
                    } else if !name.is_empty() {
                        c.tag = Some(name.to_ascii_lowercase());
                    }
                    rest = &rest[name.len()..];
                }
            }
            parts.push(c);
        }
        (!parts.is_empty()).then_some(Selector { parts })
    }

    /// Specificity `(ids, classes, tags)`.
    pub fn specificity(&self) -> (u32, u32, u32) {
        let mut ids = 0;
        let mut classes = 0;
        let mut tags = 0;
        for p in &self.parts {
            ids += p.id.is_some() as u32;
            classes += p.classes.len() as u32;
            tags += p.tag.is_some() as u32;
        }
        (ids, classes, tags)
    }

    /// True if `el` matches, given `ancestors` (outermost first).
    pub fn matches(&self, el: &Element, ancestors: &[&Element]) -> bool {
        match_parts(&self.parts, el, ancestors)
    }
}

fn match_parts(parts: &[Compound], el: &Element, ancestors: &[&Element]) -> bool {
    let Some((last, rest)) = parts.split_last() else {
        return false;
    };
    if !compound_matches(last, el) {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    // The remaining parts must match some chain of ancestors.
    for (i, anc) in ancestors.iter().enumerate().rev() {
        if match_parts(rest, anc, &ancestors[..i]) {
            return true;
        }
    }
    false
}

fn compound_matches(c: &Compound, el: &Element) -> bool {
    if let Some(t) = &c.tag
        && *t != el.tag
    {
        return false;
    }
    let classes = el.classes();
    if !c
        .classes
        .iter()
        .all(|cl| classes.iter().any(|c| c.eq_ignore_ascii_case(cl)))
    {
        return false;
    }
    if let Some(id) = &c.id
        && !el.attr("id").is_some_and(|i| i.eq_ignore_ascii_case(id))
    {
        return false;
    }
    true
}

// ---- rules and declarations -----------------------------------------------------

/// One stylesheet rule.
#[derive(Clone, Debug)]
pub struct Rule {
    /// The selector.
    pub sel: Selector,
    /// Specificity.
    pub spec: (u32, u32, u32),
    /// Source order (later wins ties).
    pub order: usize,
    /// Declarations `(name, value)`, names lower-cased.
    pub decls: Vec<(String, String)>,
}

/// Parses a stylesheet: `sel, sel { name: value; ... }` blocks. Comments are
/// stripped; at-rules (`@media`, ...) are skipped whole.
pub fn parse_stylesheet(src: &str) -> Vec<Rule> {
    let src = strip_comments(src);
    let mut rules = Vec::new();
    let mut order = 0;
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Skip whitespace.
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'@' {
            // At-rule: skip to its block's closing brace (or next ';'...).
            let mut depth = 0;
            while i < bytes.len() {
                match bytes[i] {
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    b';' if depth == 0 => {
                        i += 1;
                        break;
                    }
                    _ => {}
                }
                i += 1;
            }
            continue;
        }
        let sel_start = i;
        while i < bytes.len() && bytes[i] != b'{' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let sel_text = &src[sel_start..i];
        i += 1; // '{'
        let body_start = i;
        let mut depth = 1;
        while i < bytes.len() && depth > 0 {
            match bytes[i] {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            i += 1;
        }
        let body = &src[body_start..i.saturating_sub(1).max(body_start)];
        for sel in sel_text.split(',') {
            if let Some(s) = Selector::parse(sel) {
                let spec = s.specificity();
                rules.push(Rule {
                    sel: s,
                    spec,
                    order,
                    decls: parse_declarations(body),
                });
                order += 1;
            }
        }
    }
    rules
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        let end = rest[i + 2..]
            .find("*/")
            .map(|e| i + 2 + e + 2)
            .unwrap_or(rest.len());
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Parses `name: value; name2: value2` (a `style=""` attribute or a rule
/// body). Names are lower-cased; values keep their case.
pub fn parse_declarations(src: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in split_top(src, b';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some(colon) = part.find(':') else {
            continue;
        };
        let name = part[..colon].trim().to_ascii_lowercase();
        let value = part[colon + 1..].trim().to_owned();
        if !name.is_empty() && !value.is_empty() {
            out.push((name, value));
        }
    }
    out
}

/// Splits `s` on `sep` at parenthesis depth 0.
fn split_top(s: &str, sep: u8) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in s.bytes().enumerate() {
        match c {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ if depth == 0 && c == sep => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// Splits on whitespace at parenthesis depth 0.
pub fn split_ws_top(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ if depth == 0 && c.is_whitespace() => {
                if let Some(st) = start.take() {
                    out.push(&s[st..i]);
                }
                continue;
            }
            _ => {}
        }
        start.get_or_insert(i);
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

// ---- CSS variables ---------------------------------------------------------------

/// Substitutes every `var(--name)` in `value` with the variable's (recursively
/// substituted) value. Unknown variables are an error (the declaration is
/// dropped by the caller).
pub fn substitute_vars(value: &str, vars: &HashMap<String, String>) -> Result<String, String> {
    subst_depth(value, vars, 0)
}

fn subst_depth(value: &str, vars: &HashMap<String, String>, depth: u32) -> Result<String, String> {
    if depth > 16 {
        return Err("var() nested too deeply".into());
    }
    if !value.contains("var(") && !value.contains("VAR(") {
        return Ok(value.to_owned());
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    loop {
        let Some(i) = find_var(rest) else {
            out.push_str(rest);
            return Ok(out);
        };
        out.push_str(&rest[..i]);
        let inner_start = i + 4;
        let Some(close) = matching_paren(&rest[inner_start..]) else {
            return Err("unbalanced var()".into());
        };
        let inner = rest[inner_start..inner_start + close].trim();
        // `var(--name, fallback)`: use the fallback when the variable is unset.
        let (name, fallback) = match split_top(inner, b',').as_slice() {
            [n] => (n.trim(), None),
            [n, f] => (n.trim(), Some(f.trim())),
            _ => (inner, None),
        };
        let raw = vars
            .get(name)
            .or_else(|| vars.get(&format!("--{name}")))
            .cloned()
            .or_else(|| fallback.map(str::to_owned));
        let Some(raw) = raw else {
            return Err(format!("unknown variable '{name}'"));
        };
        out.push_str(&subst_depth(&raw, vars, depth + 1)?);
        rest = &rest[inner_start + close + 1..];
    }
}

/// The byte index of the next `var(` (case-insensitive) in `s`.
fn find_var(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    while i + 4 <= b.len() {
        if b[i].eq_ignore_ascii_case(&b'v')
            && b[i + 1].eq_ignore_ascii_case(&b'a')
            && b[i + 2].eq_ignore_ascii_case(&b'r')
            && b[i + 3] == b'('
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The index of the `)` matching the `(` just before `s` (i.e. `s` starts
/// inside the parens).
fn matching_paren(s: &str) -> Option<usize> {
    let mut depth = 1i32;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

// ---- lengths and colours ---------------------------------------------------------

/// Parses a length: `px`, `pt`, `em`, `rem`, `%` (of `pct_base`) or a bare
/// number (px). `em` is the element's font size, `rem` the root's.
pub fn length(v: &str, em: f32, root: f32, pct_base: Option<f32>) -> Option<f32> {
    let v = v.trim();
    // `rem` before `em` (a `rem` value ends in `em`).
    let (num, unit) = if let Some(n) = v.strip_suffix("rem") {
        (n, "rem")
    } else if let Some(n) = v.strip_suffix("px") {
        (n, "px")
    } else if let Some(n) = v.strip_suffix("pt") {
        (n, "pt")
    } else if let Some(n) = v.strip_suffix("em") {
        (n, "em")
    } else if let Some(n) = v.strip_suffix('%') {
        (n, "%")
    } else {
        (v, "")
    };
    let n: f32 = num.trim().parse().ok()?;
    Some(match unit {
        "px" | "" => n,
        "pt" => n * 96.0 / 72.0,
        "em" => n * em,
        "rem" => n * root,
        "%" => n / 100.0 * pct_base?,
        _ => return None,
    })
}

/// Whether `v` is a length in absolute units: `px`, `pt` or a bare number
/// (not `em`, `rem` or `%`, which follow the font size or the container).
pub fn is_absolute_length(v: &str) -> bool {
    let v = v.trim();
    !(v.ends_with("em") || v.ends_with('%'))
}

/// Parses a colour with `hl_syntax::parse_color` (hex, named, rgb/hsl,
/// `color()` mod, ...).
pub fn color(v: &str) -> Option<Rgba> {
    hl_syntax::parse_color(v.trim()).ok()
}

// ---- applying declarations ---------------------------------------------------------

/// Context for applying declarations of one element.
pub struct ApplyCtx<'a> {
    /// The element's parent font size (for `font-size` em/%).
    pub parent_font: f32,
    /// The root font size (rem).
    pub root_font: f32,
    /// Device pixels per DIP. An absolute `font-size` (`16px`) is in DIPs,
    /// like Sublime's, so it is multiplied by this; `em` and `rem` sizes
    /// already derive from device-px font sizes.
    pub scale: f32,
    /// Containing block width (for % of width/max-width).
    pub contain_w: Option<f32>,
    /// The variable scope.
    pub vars: &'a HashMap<String, String>,
}

/// Applies one declaration to `style`. Unknown properties and bad values are
/// ignored (minihtml is forgiving).
pub fn apply(style: &mut Style, name: &str, value: &str, cx: &ApplyCtx) {
    let Ok(value) = substitute_vars(value, cx.vars) else {
        return;
    };
    let v = value.trim();
    let em = style.font_size;
    match name {
        "color" => {
            if let Some(c) = color(v) {
                style.color = c;
            }
        }
        "background-color" | "background" => {
            style.background = color(v).filter(|c| c.a > 0);
        }
        "padding" => apply_box4(&mut style.padding, v, em, cx.root_font, cx.contain_w),
        "padding-top" => box_side(&mut style.padding, 0, v, em, cx.root_font, cx.contain_w),
        "padding-right" => box_side(&mut style.padding, 1, v, em, cx.root_font, cx.contain_w),
        "padding-bottom" => box_side(&mut style.padding, 2, v, em, cx.root_font, cx.contain_w),
        "padding-left" => box_side(&mut style.padding, 3, v, em, cx.root_font, cx.contain_w),
        "margin" => apply_box4(&mut style.margin, v, em, cx.root_font, cx.contain_w),
        "margin-top" => box_side(&mut style.margin, 0, v, em, cx.root_font, cx.contain_w),
        "margin-right" => box_side(&mut style.margin, 1, v, em, cx.root_font, cx.contain_w),
        "margin-bottom" => box_side(&mut style.margin, 2, v, em, cx.root_font, cx.contain_w),
        "margin-left" => box_side(&mut style.margin, 3, v, em, cx.root_font, cx.contain_w),
        "border" => border_shorthand(style, v, &mut [0, 1, 2, 3], em, cx.root_font, cx.contain_w),
        "border-top" => border_shorthand(style, v, &mut [0], em, cx.root_font, cx.contain_w),
        "border-right" => border_shorthand(style, v, &mut [1], em, cx.root_font, cx.contain_w),
        "border-bottom" => border_shorthand(style, v, &mut [2], em, cx.root_font, cx.contain_w),
        "border-left" => border_shorthand(style, v, &mut [3], em, cx.root_font, cx.contain_w),
        "border-width" => {
            apply_box4(&mut style.border_width, v, em, cx.root_font, cx.contain_w);
        }
        "border-top-width" => box_side(
            &mut style.border_width,
            0,
            v,
            em,
            cx.root_font,
            cx.contain_w,
        ),
        "border-right-width" => box_side(
            &mut style.border_width,
            1,
            v,
            em,
            cx.root_font,
            cx.contain_w,
        ),
        "border-bottom-width" => box_side(
            &mut style.border_width,
            2,
            v,
            em,
            cx.root_font,
            cx.contain_w,
        ),
        "border-left-width" => box_side(
            &mut style.border_width,
            3,
            v,
            em,
            cx.root_font,
            cx.contain_w,
        ),
        "border-style" => {
            let vals = expand4(v);
            for (i, val) in vals.iter().take(4).enumerate() {
                style.border_solid[i] = val.trim() == "solid";
            }
        }
        "border-top-style" => style.border_solid[0] = v == "solid",
        "border-right-style" => style.border_solid[1] = v == "solid",
        "border-bottom-style" => style.border_solid[2] = v == "solid",
        "border-left-style" => style.border_solid[3] = v == "solid",
        "border-color" => {
            let vals = expand4(v);
            for (i, val) in vals.iter().take(4).enumerate() {
                style.border_color[i] = color(val);
            }
        }
        "border-top-color" => style.border_color[0] = color(v),
        "border-right-color" => style.border_color[1] = color(v),
        "border-bottom-color" => style.border_color[2] = color(v),
        "border-left-color" => style.border_color[3] = color(v),
        "border-radius" => {
            if let Some(r) = split_ws_top(v)
                .first()
                .and_then(|t| length(t, em, cx.root_font, None))
            {
                style.border_radius = r.max(0.0);
            }
        }
        "font-size" => {
            if let Some(f) = length(v, cx.parent_font, cx.root_font, Some(cx.parent_font)) {
                let f = if is_absolute_length(v) {
                    f * cx.scale
                } else {
                    f
                };
                style.font_size = f.max(1.0);
            }
        }
        "font-family" => {
            style.mono = split_ws_top(v)
                .join(",")
                .split(',')
                .any(|f| is_mono_family(f.trim().trim_matches('"').trim_matches('\'')));
        }
        "font-weight" => {
            style.bold = match v {
                "bold" | "bolder" => true,
                "normal" | "lighter" => false,
                n => n.parse::<u32>().is_ok_and(|w| w >= 600),
            };
        }
        "font-style" => {
            style.italic = matches!(v, "italic" | "oblique");
        }
        "text-decoration" | "text-decoration-line" => {
            style.underline = v.split_whitespace().any(|t| t == "underline");
            if v.split_whitespace().any(|t| t == "none") {
                style.underline = false;
            }
        }
        "display" => {
            style.display = match v {
                "block" | "list-item" => Display::Block,
                "inline" => Display::Inline,
                "inline-block" => Display::InlineBlock,
                "none" => Display::None,
                _ => style.display,
            };
        }
        "line-height" => {
            style.line_height = if v == "normal" {
                None
            } else if let Ok(mult) = v.parse::<f32>() {
                // A unitless number is a multiplier of the font size.
                Some(mult * em)
            } else {
                length(v, em, cx.root_font, Some(em))
            };
        }
        "width" => {
            style.width = length(v, em, cx.root_font, cx.contain_w);
            style.size_abs[0] = is_absolute_length(v);
        }
        "height" => {
            style.height = length(v, em, cx.root_font, None);
            style.size_abs[1] = is_absolute_length(v);
        }
        "max-width" => style.max_width = length(v, em, cx.root_font, cx.contain_w),
        "white-space" => match v {
            "pre" => {
                style.pre = true;
                style.wrap = false;
            }
            "pre-wrap" => {
                style.pre = true;
                style.wrap = true;
            }
            "nowrap" => {
                style.pre = false;
                style.wrap = false;
            }
            _ => {
                style.pre = false;
                style.wrap = true;
            }
        },
        _ => {}
    }
}

fn is_mono_family(f: &str) -> bool {
    let f = f.to_ascii_lowercase();
    f == "monospace"
        || f.contains("mono")
        || matches!(
            f.as_str(),
            "menlo" | "consolas" | "courier" | "courier new" | "monaco"
        )
}

/// `1px 2px` → `[1px, 2px, 1px, 2px]`; `1px 2px 3px 4px` → as given.
fn expand4(v: &str) -> Vec<&str> {
    let t = split_ws_top(v);
    match t.len() {
        1 => vec![t[0], t[0], t[0], t[0]],
        2 => vec![t[0], t[1], t[0], t[1]],
        3 => vec![t[0], t[1], t[2], t[1]],
        _ => t,
    }
}

fn apply_box4(box4: &mut [f32; 4], v: &str, em: f32, root: f32, pct: Option<f32>) {
    let vals = expand4(v);
    for (i, val) in vals.iter().take(4).enumerate() {
        if let Some(l) = length(val, em, root, pct) {
            box4[i] = l;
        }
    }
}

fn box_side(box4: &mut [f32; 4], side: usize, v: &str, em: f32, root: f32, pct: Option<f32>) {
    if let Some(l) = length(v, em, root, pct) {
        box4[side] = l;
    }
}

#[allow(clippy::too_many_arguments)]
fn border_shorthand(
    style: &mut Style,
    v: &str,
    sides: &mut [usize],
    em: f32,
    root: f32,
    pct: Option<f32>,
) {
    for tok in split_ws_top(v) {
        if tok == "solid" {
            for &s in sides.iter() {
                style.border_solid[s] = true;
            }
        } else if tok == "none" {
            for &s in sides.iter() {
                style.border_solid[s] = false;
            }
        } else if let Some(w) = length(tok, em, root, pct) {
            for &s in sides.iter() {
                style.border_width[s] = w;
            }
        } else if let Some(c) = color(tok) {
            for &s in sides.iter() {
                style.border_color[s] = Some(c);
            }
        }
    }
}

/// The built-in default CSS variables, used for any variable the caller does
/// not provide (a colour scheme normally supplies all of them).
pub fn builtin_vars() -> HashMap<String, String> {
    [
        ("--background", "#ffffff"),
        ("--foreground", "#000000"),
        ("--accent", "#0a66d0"),
        ("--redish", "#c03030"),
        ("--orangish", "#c07020"),
        ("--yellowish", "#909000"),
        ("--greenish", "#208040"),
        ("--cyanish", "#208090"),
        ("--bluish", "#3050c0"),
        ("--purplish", "#7040b0"),
        ("--pinkish", "#c04080"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// The default ("user agent") declarations for `tag`, applied before any
/// stylesheet rule. Values may use `var()`.
pub fn tag_defaults(tag: &str) -> Vec<(&'static str, &'static str)> {
    match tag {
        "html" | "body" | "div" | "li" | "blockquote" => vec![("display", "block")],
        "head" | "style" | "script" | "title" => vec![("display", "none")],
        "b" | "strong" => vec![("display", "inline"), ("font-weight", "bold")],
        "i" | "em" => vec![("display", "inline"), ("font-style", "italic")],
        "u" => vec![("display", "inline"), ("text-decoration", "underline")],
        "a" => vec![
            ("display", "inline"),
            ("color", "var(--bluish)"),
            ("text-decoration", "underline"),
        ],
        "big" => vec![("display", "inline"), ("font-size", "1.2em")],
        "small" => vec![("display", "inline"), ("font-size", "0.8em")],
        "code" | "tt" | "var" => vec![("display", "inline"), ("font-family", "monospace")],
        "pre" => vec![
            ("display", "block"),
            ("font-family", "monospace"),
            ("white-space", "pre"),
            ("margin", "0.5em 0"),
        ],
        "p" => vec![("display", "block"), ("margin", "0.5em 0")],
        "h1" => vec![
            ("display", "block"),
            ("font-size", "1.7em"),
            ("font-weight", "bold"),
            ("margin", "0.5em 0"),
        ],
        "h2" => vec![
            ("display", "block"),
            ("font-size", "1.5em"),
            ("font-weight", "bold"),
            ("margin", "0.5em 0"),
        ],
        "h3" => vec![
            ("display", "block"),
            ("font-size", "1.3em"),
            ("font-weight", "bold"),
            ("margin", "0.5em 0"),
        ],
        "h4" => vec![
            ("display", "block"),
            ("font-size", "1.15em"),
            ("font-weight", "bold"),
            ("margin", "0.5em 0"),
        ],
        "h5" => vec![
            ("display", "block"),
            ("font-size", "1em"),
            ("font-weight", "bold"),
            ("margin", "0.5em 0"),
        ],
        "h6" => vec![
            ("display", "block"),
            ("font-size", "0.85em"),
            ("font-weight", "bold"),
            ("margin", "0.5em 0"),
        ],
        "ul" | "ol" => vec![
            ("display", "block"),
            ("margin", "0.5em 0"),
            ("padding-left", "1.6em"),
        ],
        // br, img, span and everything unknown: inline, no defaults.
        _ => vec![("display", "inline")],
    }
}

// ---- the styled tree ---------------------------------------------------------------

/// A DOM node with its computed style.
#[derive(Clone, Debug)]
pub struct SNode {
    /// Tag name (`""` for the virtual root).
    pub tag: String,
    /// Computed style.
    pub style: Style,
    /// `href` of an `<a>`.
    pub href: Option<String>,
    /// The list marker of an `<li>` (`"• "`, `"1. "`, ...).
    pub marker: Option<String>,
    /// The loaded picture of an `<img>` (see [`crate::images`]); `None` when
    /// the tag is not an image or its `src` could not be loaded.
    pub img: Option<ImgInfo>,
    /// Children.
    pub children: Vec<SChild>,
}

/// A loaded `<img>`: the source and the `width` / `height` attributes.
#[derive(Clone, Debug)]
pub struct ImgInfo {
    /// The loaded image source: decoded pixels, or an SVG that the layout
    /// rasterises at the size it gives the box.
    pub image: crate::images::ImageSource,
    /// Image pixels per CSS px (`0.5` for `name@2x.png`, else `1`).
    pub density: f32,
    /// The `width` attribute, unparsed.
    pub attr_width: Option<String>,
    /// The `height` attribute, unparsed.
    pub attr_height: Option<String>,
}

/// A styled child: an element or character data.
#[derive(Clone, Debug)]
pub enum SChild {
    /// An element.
    Node(Box<SNode>),
    /// Text (uses the enclosing node's style).
    Text(String),
}

/// Builds the styled tree from parsed `dom` nodes. `rules` are the stylesheet
/// rules (in order), `vars0` the caller's initial variables (merged over the
/// built-in ones), `root_font` the root font size in px.
pub fn build_tree(
    dom: &[Node],
    rules: &[Rule],
    vars0: &HashMap<String, String>,
    root_font: f32,
    scale: f32,
) -> SNode {
    let mut vars = builtin_vars();
    vars.extend(vars0.iter().map(|(k, v)| (k.clone(), v.clone())));
    let fg = vars
        .get("--foreground")
        .and_then(|v| substitute_vars(v, &vars).ok())
        .and_then(|v| color(&v))
        .unwrap_or(Rgba::BLACK);
    let root_style = Style::root(root_font, fg);
    // Find or synthesise the root `html` element.
    let (root_el, extra): (Element, Vec<Node>) = match dom.iter().find_map(|n| match n {
        Node::El(e) if e.tag == "html" => Some(e.clone()),
        _ => None,
    }) {
        Some(e) => {
            let extra: Vec<Node> = dom
                .iter()
                .filter(|n| !matches!(n, Node::El(e) if e.tag == "html"))
                .cloned()
                .collect();
            (e, extra)
        }
        None => (
            Element {
                tag: "html".into(),
                attrs: Vec::new(),
                children: Vec::new(),
            },
            dom.to_vec(),
        ),
    };
    let mut root_children = root_el.children.clone();
    root_children.extend(extra);
    let root_el = Element {
        children: root_children,
        ..root_el
    };
    let mut root = compute_with_ancestors(
        &root_el,
        &root_style,
        &vars,
        rules,
        root_font,
        scale,
        None,
        0,
        None,
        &[],
    );
    root.tag = "html".into();
    root
}

/// One cascaded declaration: `(specificity, order, name, value)`.
type CascadeDecl = ((u32, u32, u32), usize, String, String);

/// Computes one element's styled node, with the ancestor chain for
/// descendant selectors. `list_depth` is the nesting depth of enclosing
/// lists (for the `<li>` marker); `marker` is set for `<li>` children of a
/// list.
#[allow(clippy::too_many_arguments)]
fn compute_with_ancestors(
    el: &Element,
    parent: &Style,
    parent_vars: &HashMap<String, String>,
    rules: &[Rule],
    root_font: f32,
    scale: f32,
    contain_w: Option<f32>,
    list_depth: usize,
    marker: Option<String>,
    ancestors: &[&Element],
) -> SNode {
    let mut style = parent.inherit();
    let mut vars = parent_vars.clone();

    let mut owned: Vec<CascadeDecl> = Vec::new();
    for (k, v) in tag_defaults(&el.tag) {
        owned.push(((0, 0, 0), usize::MIN, k.to_string(), v.to_string()));
    }
    let mut hits: Vec<(&Rule, usize)> = Vec::new();
    for (i, r) in rules.iter().enumerate() {
        if r.sel.matches(el, ancestors) {
            hits.push((r, i));
        }
    }
    hits.sort_by(|a, b| a.0.spec.cmp(&b.0.spec).then(a.0.order.cmp(&b.0.order)));
    for (r, _) in &hits {
        for (n, v) in &r.decls {
            owned.push((r.spec, r.order, n.clone(), v.clone()));
        }
    }
    if let Some(s) = el.attr("style") {
        for (n, v) in parse_declarations(s) {
            owned.push(((u32::MAX, u32::MAX, u32::MAX), usize::MAX, n, v));
        }
    }
    owned.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));

    for (_, _, n, v) in &owned {
        if n.starts_with("--")
            && let Ok(val) = substitute_vars(v, &vars)
        {
            vars.insert(n.clone(), val);
        }
    }
    let cx = ApplyCtx {
        parent_font: parent.font_size,
        root_font,
        scale,
        contain_w,
        vars: &vars,
    };
    for (_, _, n, v) in &owned {
        if n == "font-size" {
            apply(&mut style, n, v, &cx);
        }
    }
    for (_, _, n, v) in &owned {
        if n != "font-size" && !n.starts_with("--") {
            apply(&mut style, n, v, &cx);
        }
    }

    // `rem` is the root element's font size, so a stylesheet's
    // `html { font-size: .. }` rescales it for everything below.
    let root_font = if ancestors.is_empty() {
        style.font_size
    } else {
        root_font
    };
    let mut children = Vec::new();
    let mut li_index = 0usize;
    let ordered = el.tag == "ol";
    let is_list = el.tag == "ul" || ordered;
    let child_depth = if is_list { list_depth + 1 } else { list_depth };
    let mut child_ancestors: Vec<&Element> = ancestors.to_vec();
    child_ancestors.push(el);
    for c in &el.children {
        match c {
            Node::Text(t) => children.push(SChild::Text(t.clone())),
            Node::El(child) => {
                let child_marker = if is_list && child.tag == "li" {
                    let m = if ordered {
                        format!("{}. ", li_index + 1)
                    } else {
                        match list_depth % 3 {
                            0 => "• ",
                            1 => "◦ ",
                            _ => "▪ ",
                        }
                        .to_string()
                    };
                    li_index += 1;
                    Some(m)
                } else {
                    None
                };
                let node = compute_with_ancestors(
                    child,
                    &style,
                    &vars,
                    rules,
                    root_font,
                    scale,
                    contain_w,
                    child_depth,
                    child_marker,
                    &child_ancestors,
                );
                children.push(SChild::Node(Box::new(node)));
            }
        }
    }

    let img = if el.tag == "img" {
        el.attr("src")
            .and_then(crate::images::load)
            .map(|(image, density)| ImgInfo {
                image,
                density,
                attr_width: el.attr("width").map(str::to_owned),
                attr_height: el.attr("height").map(str::to_owned),
            })
    } else {
        None
    };

    SNode {
        tag: el.tag.clone(),
        style,
        href: el.attr("href").map(str::to_owned),
        marker,
        img,
        children,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html;

    fn parse_rules(css: &str) -> Vec<Rule> {
        parse_stylesheet(css)
    }

    #[test]
    fn selector_parse_and_specificity() {
        let s = Selector::parse("div.error#main").unwrap();
        assert_eq!(s.specificity(), (1, 1, 1));
        let s = Selector::parse("html body p").unwrap();
        assert_eq!(s.specificity(), (0, 0, 3));
        assert_eq!(s.parts.len(), 3);
        let s = Selector::parse("a:hover").unwrap();
        assert_eq!(s.parts[0].tag.as_deref(), Some("a"));
        assert!(Selector::parse("   ").is_none());
        let s = Selector::parse("*").unwrap();
        assert_eq!(s.parts[0].tag, None);
    }

    #[test]
    fn selector_matching() {
        let dom =
            html::parse("<html><body><div class=\"a b\" id=\"x\"><p>hi</p></div></body></html>");
        let html_el = match &dom[0] {
            Node::El(e) => e,
            _ => panic!(),
        };
        let body = match &html_el.children[0] {
            Node::El(e) => e,
            _ => panic!(),
        };
        let div = match &body.children[0] {
            Node::El(e) => e,
            _ => panic!(),
        };
        let p = match &div.children[0] {
            Node::El(e) => e,
            _ => panic!(),
        };
        let anc = [html_el, body, div];
        assert!(Selector::parse("p").unwrap().matches(p, &anc));
        assert!(Selector::parse("div p").unwrap().matches(p, &anc));
        assert!(Selector::parse("html body div p").unwrap().matches(p, &anc));
        assert!(Selector::parse(".a").unwrap().matches(div, &anc[..2]));
        assert!(Selector::parse("div.a.b").unwrap().matches(div, &anc[..2]));
        assert!(Selector::parse("#x").unwrap().matches(div, &anc[..2]));
        assert!(!Selector::parse(".c").unwrap().matches(div, &anc[..2]));
        assert!(!Selector::parse("span p").unwrap().matches(p, &anc));
        assert!(Selector::parse("body > p").unwrap().matches(p, &anc)); // '>' treated as descendant
    }

    #[test]
    fn stylesheet_parsing() {
        let rules = parse_rules(
            "/* c */ p, .x { color: red; margin: 1px 2px; }\n@media screen { p { color: blue } }\n#a { color: #fff }",
        );
        assert_eq!(rules.len(), 3); // the @media block is skipped
        assert_eq!(rules[0].decls.len(), 2);
        assert_eq!(rules[0].decls[0], ("color".to_string(), "red".to_string()));
        assert_eq!(rules[2].sel.specificity(), (1, 0, 0));
    }

    #[test]
    fn declarations_parsing() {
        let d = parse_declarations("color: red; margin: 1px  2px ; bogus; x: rgb(1, 2, 3)");
        assert_eq!(
            d,
            vec![
                ("color".to_string(), "red".to_string()),
                ("margin".to_string(), "1px  2px".to_string()),
                ("x".to_string(), "rgb(1, 2, 3)".to_string()),
            ]
        );
    }

    #[test]
    fn var_substitution() {
        let vars: HashMap<String, String> =
            [("--fg", "#f00"), ("--a", "var(--fg)"), ("--pad", "4px 8px")]
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
        assert_eq!(substitute_vars("var(--fg)", &vars).unwrap(), "#f00");
        assert_eq!(substitute_vars("var(--a)", &vars).unwrap(), "#f00");
        assert_eq!(
            substitute_vars("1px solid var(--fg)", &vars).unwrap(),
            "1px solid #f00"
        );
        assert!(substitute_vars("color(var(--bg) alpha(0.5))", &vars).is_err());
        let mut vars2 = vars.clone();
        vars2.insert("--bg".into(), "#123456".into());
        assert_eq!(
            substitute_vars("color(var(--bg) alpha(0.5))", &vars2).unwrap(),
            "color(#123456 alpha(0.5))"
        );
        // fallback
        assert_eq!(substitute_vars("var(--nope, 7px)", &vars).unwrap(), "7px");
        // cycle
        let mut cyc = HashMap::new();
        cyc.insert("--x".to_string(), "var(--y)".to_string());
        cyc.insert("--y".to_string(), "var(--x)".to_string());
        assert!(substitute_vars("var(--x)", &cyc).is_err());
    }

    #[test]
    fn lengths() {
        assert_eq!(length("10px", 14.0, 14.0, None), Some(10.0));
        assert_eq!(length("2em", 14.0, 16.0, None), Some(28.0));
        assert_eq!(length("1.5rem", 14.0, 16.0, None), Some(24.0));
        assert_eq!(length("50%", 14.0, 14.0, Some(200.0)), Some(100.0));
        assert_eq!(length("12pt", 14.0, 14.0, None), Some(16.0));
        assert_eq!(length("7", 14.0, 14.0, None), Some(7.0));
        assert_eq!(length("50%", 14.0, 14.0, None), None);
        assert_eq!(length("x", 14.0, 14.0, None), None);
    }

    #[test]
    fn cascade_specificity_order() {
        let css = "p { color: #111111 } .warn { color: #222222 } #main { color: #333333 } p.warn { color: #444444 }";
        let rules = parse_rules(css);
        let dom = html::parse("<p class=\"warn\" id=\"main\">x</p>");
        let tree = build_tree(&dom, &rules, &HashMap::new(), 14.0, 1.0);
        // p is wrapped in a virtual html root.
        let html = &tree;
        let bodyless = match &html.children[0] {
            SChild::Node(n) => n,
            _ => panic!(),
        };
        assert_eq!(bodyless.tag, "p");
        // #main (1,0,0) beats .warn (0,1,0) and p.warn (0,1,1).
        assert_eq!(bodyless.style.color, Rgba::from_hex("#333333").unwrap());
    }

    #[test]
    fn inline_style_wins() {
        let rules = parse_rules("p { color: #111111 }");
        let dom = html::parse("<p style=\"color: #abcdef\">x</p>");
        let tree = build_tree(&dom, &rules, &HashMap::new(), 14.0, 1.0);
        let p = match &tree.children[0] {
            SChild::Node(n) => n,
            _ => panic!(),
        };
        assert_eq!(p.style.color, Rgba::from_hex("#abcdef").unwrap());
    }

    #[test]
    fn var_in_css_and_color_mod() {
        let css = "html { --fg: #102030 } p { color: var(--fg); background-color: color(var(--fg) alpha(0.5)) }";
        let rules = parse_rules(css);
        let dom = html::parse("<html><body><p>x</p></body></html>");
        let tree = build_tree(&dom, &rules, &HashMap::new(), 14.0, 1.0);
        let body = match &tree.children[0] {
            SChild::Node(n) => n,
            _ => panic!(),
        };
        let p = match &body.children[0] {
            SChild::Node(n) => n,
            _ => panic!(),
        };
        assert_eq!(p.style.color, Rgba::from_hex("#102030").unwrap());
        assert_eq!(p.style.background, Some(Rgba::new(0x10, 0x20, 0x30, 128)));
    }

    #[test]
    fn caller_variables_override_builtins() {
        let mut vars = HashMap::new();
        vars.insert("--foreground".to_string(), "#ff00ff".to_string());
        let dom = html::parse("<p>x</p>");
        let tree = build_tree(&dom, &[], &vars, 14.0, 1.0);
        // The virtual root's colour is --foreground; p inherits it.
        let p = match &tree.children[0] {
            SChild::Node(n) => n,
            _ => panic!(),
        };
        assert_eq!(p.style.color, Rgba::from_hex("#ff00ff").unwrap());
    }

    #[test]
    fn display_none_and_tag_defaults() {
        let dom = html::parse("<head><style>p{color:red}</style></head><p>x</p><b>y</b>");
        let tree = build_tree(
            &dom,
            &parse_rules("p{color:red}"),
            &HashMap::new(),
            14.0,
            1.0,
        );
        let head = match &tree.children[0] {
            SChild::Node(n) => n,
            _ => panic!(),
        };
        assert_eq!(head.style.display, Display::None);
        let p = match &tree.children[1] {
            SChild::Node(n) => n,
            _ => panic!(),
        };
        assert_eq!(p.style.display, Display::Block);
        assert_eq!(p.style.color, Rgba::rgb(255, 0, 0));
        let b = match &tree.children[2] {
            SChild::Node(n) => n,
            _ => panic!(),
        };
        assert!(b.style.bold);
        assert_eq!(b.style.display, Display::Inline);
    }

    #[test]
    fn shorthand_boxes_and_borders() {
        let mut style = Style::root(14.0, Rgba::BLACK);
        let vars = HashMap::new();
        let cx = ApplyCtx {
            parent_font: 14.0,
            root_font: 14.0,
            scale: 1.0,
            contain_w: Some(400.0),
            vars: &vars,
        };
        apply(&mut style, "padding", "1px 2px", &cx);
        assert_eq!(style.padding, [1.0, 2.0, 1.0, 2.0]);
        apply(&mut style, "margin", "10%", &cx);
        assert_eq!(style.margin, [40.0; 4]);
        apply(&mut style, "border", "2px solid rgb(1, 2, 3)", &cx);
        assert_eq!(style.border_width, [2.0; 4]);
        assert!(style.border_solid.iter().all(|b| *b));
        assert_eq!(style.border_color[0], Some(Rgba::rgb(1, 2, 3)));
        apply(&mut style, "border-left-color", "red", &cx);
        assert_eq!(style.border_color[3], Some(Rgba::rgb(255, 0, 0)));
        apply(&mut style, "border-radius", "4px", &cx);
        assert_eq!(style.border_radius, 4.0);
        apply(&mut style, "line-height", "1.5", &cx);
        assert_eq!(style.line_height, Some(21.0));
        apply(&mut style, "width", "50%", &cx);
        assert_eq!(style.width, Some(200.0));
        apply(&mut style, "white-space", "pre", &cx);
        assert!(style.pre && !style.wrap);
        apply(&mut style, "font-family", "\"SF Mono\", monospace", &cx);
        assert!(style.mono);
        apply(&mut style, "font-weight", "700", &cx);
        assert!(style.bold);
        apply(&mut style, "text-decoration", "underline", &cx);
        assert!(style.underline);
        apply(&mut style, "display", "none", &cx);
        assert_eq!(style.display, Display::None);
        // Unknown property and bad value are ignored.
        apply(&mut style, "frobnicate", "1px", &cx);
        apply(&mut style, "color", "not-a-color", &cx);
    }
}
