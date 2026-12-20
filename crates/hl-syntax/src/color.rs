//! Colour parsing for colour schemes: hex, `rgb()`, `hsl()`, CSS names,
//! `var()` and the CSS-colour-mod `color()` function.

use hl_style::Rgba;

/// Resolves `var(name)` references while parsing.
pub(crate) trait Vars {
    /// The colour of variable `name`, or an error message.
    fn lookup(&self, name: &str) -> Result<Rgba, String>;
}

struct NoVars;
impl Vars for NoVars {
    fn lookup(&self, name: &str) -> Result<Rgba, String> {
        Err(format!("unknown variable '{name}'"))
    }
}

/// Parses a colour expression that uses no variables.
///
/// Supports `#rgb[a]`, `#rrggbb[aa]`, `rgb()/rgba()`, `hsl()/hsla()`, CSS
/// named colours and `color(<base> <adjusters>)` with `alpha`/`a`,
/// `lightness`/`l`, `saturation`/`s`, `hue`/`h`, `blend` and `blenda`.
pub fn parse_color(s: &str) -> Result<Rgba, String> {
    parse_with(s, &NoVars, 0)
}

const MAX_DEPTH: u32 = 32;

pub(crate) fn parse_with(s: &str, vars: &dyn Vars, depth: u32) -> Result<Rgba, String> {
    if depth > MAX_DEPTH {
        return Err("colour expression nested too deeply".into());
    }
    let s = s.trim();
    if s.is_empty() {
        return Err("empty colour".into());
    }
    // Real-world schemes leave trailing parentheses off (for example
    // `color(var(a) blend(#000 92%)`); close them at the outermost level.
    let closed;
    let s = if depth == 0
        && let Some(missing) = unclosed_parens(s)
    {
        closed = format!("{s}{}", ")".repeat(missing));
        closed.as_str()
    } else {
        s
    };
    if s.starts_with('#') {
        return Rgba::from_hex(s).ok_or_else(|| format!("invalid hex colour '{s}'"));
    }
    if let Some(open) = s.find('(') {
        if !closes_at_end(s, open) {
            return Err(format!("malformed colour '{s}'"));
        }
        let name = s[..open].trim().to_ascii_lowercase();
        let args = &s[open + 1..s.len() - 1];
        return match name.as_str() {
            "rgb" | "rgba" => rgb_fn(args),
            "hsl" | "hsla" => hsl_fn(args),
            "var" => vars.lookup(args.trim()),
            "color" => color_fn(args, vars, depth),
            _ => Err(format!("unknown colour function '{name}'")),
        };
    }
    named(s).ok_or_else(|| format!("unknown colour '{s}'"))
}

/// How many `)` are missing at the end of `s`, if any (never when a `)`
/// has no matching `(`).
fn unclosed_parens(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for c in s.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    (depth > 0).then_some(depth)
}

/// True if the `(` at `open` is closed by the final char of `s`.
fn closes_at_end(s: &str, open: usize) -> bool {
    let mut depth = 0usize;
    for (i, c) in s.char_indices().skip_while(|(i, _)| *i < open) {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = match depth.checked_sub(1) {
                    Some(d) => d,
                    None => return false,
                };
                if depth == 0 {
                    return i + 1 == s.len();
                }
            }
            _ => {}
        }
    }
    false
}

/// Splits on whitespace, commas and `/` at parenthesis depth 0.
fn split_top(s: &str) -> Result<Vec<&str>, String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (i, c) in s.char_indices() {
        match c {
            '(' => {
                depth += 1;
                start.get_or_insert(i);
            }
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return Err("unbalanced ')'".into());
                }
            }
            c if depth == 0 && (c.is_whitespace() || c == ',' || c == '/') => {
                if let Some(st) = start.take() {
                    out.push(&s[st..i]);
                }
            }
            _ => {
                start.get_or_insert(i);
            }
        }
    }
    if depth != 0 {
        return Err("unbalanced '('".into());
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    Ok(out)
}

fn number(t: &str) -> Result<f64, String> {
    t.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("invalid number '{t}'"))
}

/// A number that may carry a `%` suffix; percentages are returned as 0..1.
fn frac_or_number(t: &str) -> Result<(f64, bool), String> {
    match t.strip_suffix('%') {
        Some(p) => Ok((number(p)? / 100.0, true)),
        None => Ok((number(t)?, false)),
    }
}

fn alpha_token(t: &str) -> Result<f64, String> {
    Ok(frac_or_number(t)?.0.clamp(0.0, 1.0))
}

fn to_u8(v: f64) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

fn rgb_fn(args: &str) -> Result<Rgba, String> {
    let t = split_top(args)?;
    if t.len() != 3 && t.len() != 4 {
        return Err("rgb() takes 3 or 4 arguments".into());
    }
    let ch = |s: &str| -> Result<u8, String> {
        let (v, pct) = frac_or_number(s)?;
        Ok(to_u8(if pct { v * 255.0 } else { v }))
    };
    let a = if t.len() == 4 {
        alpha_token(t[3])?
    } else {
        1.0
    };
    Ok(Rgba::new(ch(t[0])?, ch(t[1])?, ch(t[2])?, to_u8(a * 255.0)))
}

fn hue_token(t: &str) -> Result<f64, String> {
    let t = t.strip_suffix("deg").unwrap_or(t);
    Ok(number(t)?.rem_euclid(360.0))
}

fn hsl_fn(args: &str) -> Result<Rgba, String> {
    let t = split_top(args)?;
    if t.len() != 3 && t.len() != 4 {
        return Err("hsl() takes 3 or 4 arguments".into());
    }
    let pct = |s: &str| -> Result<f64, String> {
        let (v, is_pct) = frac_or_number(s)?;
        Ok((if is_pct { v } else { v / 100.0 }).clamp(0.0, 1.0))
    };
    let a = if t.len() == 4 {
        alpha_token(t[3])?
    } else {
        1.0
    };
    Ok(Hsla {
        h: hue_token(t[0])?,
        s: pct(t[1])?,
        l: pct(t[2])?,
        a,
    }
    .to_rgba())
}

#[derive(Clone, Copy)]
struct Hsla {
    h: f64,
    s: f64,
    l: f64,
    a: f64,
}

impl Hsla {
    fn from_rgba(c: Rgba) -> Hsla {
        let [r, g, b] = [c.r, c.g, c.b].map(|v| v as f64 / 255.0);
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let l = (max + min) / 2.0;
        let d = max - min;
        let (h, s) = if d == 0.0 {
            (0.0, 0.0)
        } else {
            let s = d / (1.0 - (2.0 * l - 1.0).abs());
            let h = if max == r {
                ((g - b) / d).rem_euclid(6.0)
            } else if max == g {
                (b - r) / d + 2.0
            } else {
                (r - g) / d + 4.0
            };
            (h * 60.0, s)
        };
        Hsla {
            h,
            s,
            l,
            a: c.a as f64 / 255.0,
        }
    }

    fn to_rgba(self) -> Rgba {
        let c = (1.0 - (2.0 * self.l - 1.0).abs()) * self.s;
        let hp = self.h.rem_euclid(360.0) / 60.0;
        let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
        let (r, g, b) = match hp as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        let m = self.l - c / 2.0;
        Rgba::new(
            to_u8((r + m) * 255.0),
            to_u8((g + m) * 255.0),
            to_u8((b + m) * 255.0),
            to_u8(self.a * 255.0),
        )
    }
}

fn color_fn(args: &str, vars: &dyn Vars, depth: u32) -> Result<Rgba, String> {
    let t = split_top(args)?;
    let (base, adjusters) = t.split_first().ok_or("color() needs a base colour")?;
    let mut c = parse_with(base, vars, depth + 1)?;
    for adj in adjusters {
        let open = adj
            .find('(')
            .filter(|&o| closes_at_end(adj, o))
            .ok_or_else(|| format!("malformed colour adjuster '{adj}'"))?;
        let name = adj[..open].trim().to_ascii_lowercase();
        let inner = split_top(&adj[open + 1..adj.len() - 1])?;
        c = match name.as_str() {
            "alpha" | "a" => {
                let mut h = Hsla::from_rgba(c);
                let a = adjust(h.a, &inner, false)?;
                h.a = a;
                Rgba {
                    a: to_u8(a * 255.0),
                    ..c
                }
            }
            "lightness" | "l" => {
                let mut h = Hsla::from_rgba(c);
                h.l = adjust(h.l, &inner, true)?;
                h.to_rgba()
            }
            "saturation" | "s" => {
                let mut h = Hsla::from_rgba(c);
                h.s = adjust(h.s, &inner, true)?;
                h.to_rgba()
            }
            "hue" | "h" => {
                let mut h = Hsla::from_rgba(c);
                let (op, v) = op_and_value(&inner)?;
                let v = number(v.strip_suffix("deg").unwrap_or(v))?;
                h.h = match op {
                    Op::Set => v,
                    Op::Add => h.h + v,
                    Op::Sub => h.h - v,
                    Op::Mul => h.h * v,
                }
                .rem_euclid(360.0);
                h.to_rgba()
            }
            "blend" | "blenda" => blend(c, &inner, vars, depth, name == "blenda")?,
            _ => return Err(format!("unknown colour adjuster '{name}'")),
        };
    }
    Ok(c)
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Set,
    Add,
    Sub,
    Mul,
}

/// Splits `["+", "10%"]` / `["+10%"]` / `["50%"]` into operator and value text.
fn op_and_value<'a>(tokens: &[&'a str]) -> Result<(Op, &'a str), String> {
    let op_of = |c: char| match c {
        '+' => Some(Op::Add),
        '-' => Some(Op::Sub),
        '*' => Some(Op::Mul),
        _ => None,
    };
    match tokens {
        [t] => {
            let first = t.chars().next().ok_or("empty adjuster argument")?;
            match op_of(first) {
                Some(op) if t.len() > 1 => Ok((op, &t[1..])),
                _ => Ok((Op::Set, t)),
            }
        }
        [o, v] if o.len() == 1 && op_of(o.chars().next().unwrap_or(' ')).is_some() => {
            Ok((op_of(o.chars().next().unwrap_or(' ')).unwrap_or(Op::Set), v))
        }
        _ => Err("malformed adjuster arguments".into()),
    }
}

/// Applies an alpha/lightness/saturation adjustment to a 0..1 channel.
fn adjust(cur: f64, tokens: &[&str], plain_is_percent: bool) -> Result<f64, String> {
    let (op, v) = op_and_value(tokens)?;
    let (n, is_pct) = frac_or_number(v)?;
    let amount = if !is_pct && plain_is_percent && op != Op::Mul {
        n / 100.0
    } else {
        n
    };
    Ok(match op {
        Op::Set => amount,
        Op::Add => cur + amount,
        Op::Sub => cur - amount,
        Op::Mul => cur * amount,
    }
    .clamp(0.0, 1.0))
}

fn blend(
    base: Rgba,
    tokens: &[&str],
    vars: &dyn Vars,
    depth: u32,
    with_alpha: bool,
) -> Result<Rgba, String> {
    let [other, pct, ..] = tokens else {
        return Err("blend() needs a colour and a percentage".into());
    };
    let other = parse_with(other, vars, depth + 1)?;
    let p = pct
        .strip_suffix('%')
        .ok_or("blend() percentage must end in '%'")
        .and_then(|p| number(p).map_err(|_| "invalid blend percentage"))?
        / 100.0;
    // The percentage is the share of the *base* colour kept: `color(var(--background)
    // blend(white 85%))` is the background with a hint of white, and 0% is the
    // other colour alone (how Sublime's own themes and schemes use it).
    let p = p.clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| to_u8(a as f64 * p + b as f64 * (1.0 - p));
    Ok(Rgba::new(
        mix(base.r, other.r),
        mix(base.g, other.g),
        mix(base.b, other.b),
        if with_alpha {
            mix(base.a, other.a)
        } else {
            base.a
        },
    ))
}

fn named(name: &str) -> Option<Rgba> {
    let lower = name.to_ascii_lowercase();
    if lower == "transparent" {
        return Some(Rgba::TRANSPARENT);
    }
    NAMED
        .binary_search_by_key(&lower.as_str(), |(n, _)| n)
        .ok()
        .map(|i| {
            let v = NAMED[i].1;
            Rgba::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
        })
}

/// CSS named colours, sorted by name for binary search.
const NAMED: &[(&str, u32)] = &[
    ("aliceblue", 0xf0f8ff),
    ("antiquewhite", 0xfaebd7),
    ("aqua", 0x00ffff),
    ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff),
    ("beige", 0xf5f5dc),
    ("bisque", 0xffe4c4),
    ("black", 0x000000),
    ("blanchedalmond", 0xffebcd),
    ("blue", 0x0000ff),
    ("blueviolet", 0x8a2be2),
    ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887),
    ("cadetblue", 0x5f9ea0),
    ("chartreuse", 0x7fff00),
    ("chocolate", 0xd2691e),
    ("coral", 0xff7f50),
    ("cornflowerblue", 0x6495ed),
    ("cornsilk", 0xfff8dc),
    ("crimson", 0xdc143c),
    ("cyan", 0x00ffff),
    ("darkblue", 0x00008b),
    ("darkcyan", 0x008b8b),
    ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9),
    ("darkgreen", 0x006400),
    ("darkgrey", 0xa9a9a9),
    ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b),
    ("darkolivegreen", 0x556b2f),
    ("darkorange", 0xff8c00),
    ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000),
    ("darksalmon", 0xe9967a),
    ("darkseagreen", 0x8fbc8f),
    ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f),
    ("darkslategrey", 0x2f4f4f),
    ("darkturquoise", 0x00ced1),
    ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff),
    ("dimgray", 0x696969),
    ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff),
    ("firebrick", 0xb22222),
    ("floralwhite", 0xfffaf0),
    ("forestgreen", 0x228b22),
    ("fuchsia", 0xff00ff),
    ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff),
    ("gold", 0xffd700),
    ("goldenrod", 0xdaa520),
    ("gray", 0x808080),
    ("green", 0x008000),
    ("greenyellow", 0xadff2f),
    ("grey", 0x808080),
    ("honeydew", 0xf0fff0),
    ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082),
    ("ivory", 0xfffff0),
    ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5),
    ("lawngreen", 0x7cfc00),
    ("lemonchiffon", 0xfffacd),
    ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080),
    ("lightcyan", 0xe0ffff),
    ("lightgoldenrodyellow", 0xfafad2),
    ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90),
    ("lightgrey", 0xd3d3d3),
    ("lightpink", 0xffb6c1),
    ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa),
    ("lightskyblue", 0x87cefa),
    ("lightslategray", 0x778899),
    ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0),
    ("lime", 0x00ff00),
    ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6),
    ("magenta", 0xff00ff),
    ("maroon", 0x800000),
    ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd),
    ("mediumorchid", 0xba55d3),
    ("mediumpurple", 0x9370db),
    ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee),
    ("mediumspringgreen", 0x00fa9a),
    ("mediumturquoise", 0x48d1cc),
    ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970),
    ("mintcream", 0xf5fffa),
    ("mistyrose", 0xffe4e1),
    ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead),
    ("navy", 0x000080),
    ("oldlace", 0xfdf5e6),
    ("olive", 0x808000),
    ("olivedrab", 0x6b8e23),
    ("orange", 0xffa500),
    ("orangered", 0xff4500),
    ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa),
    ("palegreen", 0x98fb98),
    ("paleturquoise", 0xafeeee),
    ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5),
    ("peachpuff", 0xffdab9),
    ("peru", 0xcd853f),
    ("pink", 0xffc0cb),
    ("plum", 0xdda0dd),
    ("powderblue", 0xb0e0e6),
    ("purple", 0x800080),
    ("rebeccapurple", 0x663399),
    ("red", 0xff0000),
    ("rosybrown", 0xbc8f8f),
    ("royalblue", 0x4169e1),
    ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072),
    ("sandybrown", 0xf4a460),
    ("seagreen", 0x2e8b57),
    ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d),
    ("silver", 0xc0c0c0),
    ("skyblue", 0x87ceeb),
    ("slateblue", 0x6a5acd),
    ("slategray", 0x708090),
    ("slategrey", 0x708090),
    ("snow", 0xfffafa),
    ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c),
    ("teal", 0x008080),
    ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347),
    ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee),
    ("wheat", 0xf5deb3),
    ("white", 0xffffff),
    ("whitesmoke", 0xf5f5f5),
    ("yellow", 0xffff00),
    ("yellowgreen", 0x9acd32),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Rgba {
        parse_color(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn named_table_is_sorted() {
        assert!(NAMED.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(NAMED.len(), 148);
    }

    #[test]
    fn hex_forms() {
        assert_eq!(p("#f00"), Rgba::rgb(255, 0, 0));
        assert_eq!(p("#f008"), Rgba::new(255, 0, 0, 0x88));
        assert_eq!(p("#ff8000"), Rgba::rgb(255, 128, 0));
        assert_eq!(p("#ff800040"), Rgba::new(255, 128, 0, 0x40));
        assert!(parse_color("#ff80").is_ok());
        assert!(parse_color("#ff800").is_err());
    }

    #[test]
    fn rgb_forms() {
        assert_eq!(p("rgb(255, 128, 0)"), Rgba::rgb(255, 128, 0));
        assert_eq!(p("rgb(255 128 0)"), Rgba::rgb(255, 128, 0));
        assert_eq!(p("rgb(100%, 0%, 50%)"), Rgba::rgb(255, 0, 128));
        assert_eq!(p("rgba(0, 0, 0, 0.5)"), Rgba::new(0, 0, 0, 128));
        assert_eq!(p("rgb(0 0 0 / 50%)"), Rgba::new(0, 0, 0, 128));
        assert_eq!(p("RGB(1,2,3)"), Rgba::rgb(1, 2, 3));
        assert!(parse_color("rgb(1, 2)").is_err());
        assert!(parse_color("rgb(1, 2, x)").is_err());
    }

    #[test]
    fn hsl_forms() {
        assert_eq!(p("hsl(0, 100%, 50%)"), Rgba::rgb(255, 0, 0));
        assert_eq!(p("hsl(120 100% 25%)"), Rgba::rgb(0, 128, 0));
        assert_eq!(p("hsl(240deg, 100%, 50%)"), Rgba::rgb(0, 0, 255));
        assert_eq!(p("hsla(0, 0%, 100%, 0.5)"), Rgba::new(255, 255, 255, 128));
        assert_eq!(p("hsl(360, 100%, 50%)"), Rgba::rgb(255, 0, 0));
        assert_eq!(p("hsl(0, 0%, 0%)"), Rgba::BLACK);
    }

    #[test]
    fn named_colours() {
        assert_eq!(p("red"), Rgba::rgb(255, 0, 0));
        assert_eq!(p("RebeccaPurple"), Rgba::rgb(0x66, 0x33, 0x99));
        assert_eq!(p("transparent"), Rgba::TRANSPARENT);
        assert!(parse_color("nonsense").is_err());
    }

    #[test]
    fn color_alpha() {
        assert_eq!(p("color(red alpha(0.5))"), Rgba::new(255, 0, 0, 128));
        assert_eq!(p("color(red a(50%))"), Rgba::new(255, 0, 0, 128));
        assert_eq!(p("color(#ff000080 a(+ 25%))"), Rgba::new(255, 0, 0, 192));
        assert_eq!(p("color(#ff000080 a(- 25%))"), Rgba::new(255, 0, 0, 64));
        assert_eq!(p("color(#ff000080 a(* 0.5))"), Rgba::new(255, 0, 0, 64));
        assert_eq!(p("color(#ff000080 a(+25%))"), Rgba::new(255, 0, 0, 192));
        assert_eq!(p("color(red a(2))"), Rgba::rgb(255, 0, 0));
    }

    #[test]
    fn color_lightness_saturation() {
        assert_eq!(p("color(red lightness(25%))"), Rgba::rgb(128, 0, 0));
        assert_eq!(p("color(hsl(0 100% 25%) l(+ 25%))"), Rgba::rgb(255, 0, 0));
        assert_eq!(p("color(red l(- 50%))"), Rgba::rgb(0, 0, 0));
        assert_eq!(p("color(red l(* 0.5))"), Rgba::rgb(128, 0, 0));
        assert_eq!(p("color(red saturation(0%))"), Rgba::rgb(128, 128, 128));
        assert_eq!(p("color(red s(- 100%))"), Rgba::rgb(128, 128, 128));
        assert_eq!(p("color(red h(120))"), Rgba::rgb(0, 255, 0));
        assert_eq!(p("color(red h(+ 240))"), Rgba::rgb(0, 0, 255));
    }

    #[test]
    fn color_blend() {
        assert_eq!(p("color(black blend(white 50%))"), Rgba::rgb(128, 128, 128));
        // The percentage is how much of the base colour stays.
        assert_eq!(p("color(red blend(blue 100%))"), Rgba::rgb(255, 0, 0));
        assert_eq!(p("color(red blend(blue 0%))"), Rgba::rgb(0, 0, 255));
        assert_eq!(p("color(#fff blend(#000 90%))"), Rgba::rgb(230, 230, 230));
        assert_eq!(p("color(#000 blend(#fff 85%))"), Rgba::rgb(38, 38, 38));
        // blend keeps the base alpha, blenda mixes it.
        assert_eq!(p("color(#ff000000 blend(white 50%))").a, 0);
        assert_eq!(
            p("color(#ff000000 blenda(#ffffffff 50%))"),
            Rgba::new(255, 128, 128, 128)
        );
        assert_eq!(
            p("color(black blend(white 50% rgb))"),
            Rgba::rgb(128, 128, 128)
        );
    }

    #[test]
    fn color_nesting_and_chains() {
        assert_eq!(
            p("color(color(red a(50%)) blend(blue 50%) a(1))"),
            Rgba::rgb(128, 0, 128)
        );
        assert_eq!(
            p("color(rgb(255 0 0) alpha(0.5))"),
            Rgba::new(255, 0, 0, 128)
        );
    }

    #[test]
    fn errors() {
        assert!(parse_color("").is_err());
        assert!(parse_color("color()").is_err());
        assert!(parse_color("color(red frob(1))").is_err());
        assert!(parse_color("color(red alpha(abc))").is_err());
        assert!(parse_color("color(red alpha(0.5)))").is_err());
        assert!(parse_color("var(x)").is_err());
        assert!(parse_color("frob(1 2 3)").is_err());
        assert!(parse_color("rgb(1 2 3) x").is_err());
    }

    #[test]
    fn missing_closing_parens_are_added() {
        assert_eq!(
            parse_color("color(red alpha(0.5)"),
            parse_color("color(red alpha(0.5))")
        );
        assert_eq!(
            parse_color("color(#fff blend(#000 50%"),
            parse_color("color(#fff blend(#000 50%))")
        );
        assert!(parse_color("rgb(1 2 3))").is_err());
    }
}
