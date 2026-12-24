//! Block/inline layout: turns a styled tree into [`DrawCmd`]s positioned at
//! `(0, 0)`, with word wrapping at a maximum width through
//! [`hl_ui::TextMeasure`].
//!
//! The flow is CSS-like but simplified: block boxes stack vertically, runs
//! of inline content form line boxes that wrap greedily at word boundaries,
//! `<br>` forces a line break, `white-space: pre` preserves whitespace and
//! newlines, and `<li>` gets a hanging-indent marker. Boxes paint their
//! background, border and radius before their children.

use std::collections::HashMap;

use hl_ui::{DrawCmd, Point, Rect, Size, TextMeasure, TextStyle};

use crate::css::{Display, Rule, SChild, SNode, Style, build_tree, parse_stylesheet};
use crate::html::{self, Node};

/// Options for [`render`].
#[derive(Clone, Debug)]
pub struct RenderOpts {
    /// Maximum width of the rendered box in px (the wrap width).
    pub max_width: f32,
    /// The root font size in px (`1rem`; also the default `font-size`).
    pub font_size: f32,
    /// Device pixels per DIP: scales the intrinsic size of `<img>`, its
    /// `width` / `height` attributes and its CSS `width` / `height` given
    /// in absolute units (`px`, `pt`); other CSS lengths are not scaled.
    pub scale: f32,
    /// Initial CSS variables (keys include the leading `--`, values are raw
    /// CSS), merged over the built-in defaults. A colour scheme passes its
    /// `--foreground`, `--background`, `--accent`, `--*ish` here.
    pub variables: HashMap<String, String>,
}

impl Default for RenderOpts {
    fn default() -> Self {
        RenderOpts {
            max_width: 320.0,
            font_size: 14.0,
            scale: 1.0,
            variables: HashMap::new(),
        }
    }
}

/// A rendered minihtml document: draw commands and links at `(0, 0)`, plus
/// the size of the content. Callers translate the commands to place it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    /// The size of the rendered box.
    pub size: Size,
    /// Draw commands, back to front, in local coordinates.
    pub cmds: Vec<DrawCmd>,
    /// Link rectangles (local) and their `href`s.
    pub links: Vec<(Rect, String)>,
    /// The drawn words, in document order, for text selection (see
    /// [`crate::select`]).
    pub texts: Vec<crate::select::TextRun>,
}

impl Layout {
    /// The `href` of the link at `point` (local coordinates), if any.
    pub fn link_at(&self, point: Point) -> Option<&str> {
        self.links
            .iter()
            .find(|(r, _)| r.contains(point))
            .map(|(_, href)| href.as_str())
    }
}

/// Renders `src` (minihtml) into a [`Layout`]. `m` measures text; tests use
/// [`hl_ui::MonoMeasure`]. Parsing and styling never fail; unrenderable
/// constructs are skipped.
pub fn render(src: &str, opts: &RenderOpts, m: &mut dyn TextMeasure) -> Layout {
    let dom = html::parse(src);
    let mut rules: Vec<Rule> = Vec::new();
    collect_style_rules(&dom, &mut rules);
    let mut root = build_tree(&dom, &rules, &opts.variables, opts.font_size, opts.scale);
    size_images(&mut root, opts);
    let avail = intrinsic(&root, m).clamp(0.0, opts.max_width);
    let mut cmds = Vec::new();
    let mut links = Vec::new();
    let (w, h) = layout_node(&root, 0.0, 0.0, avail, m, &mut cmds, &mut links);
    let texts = crate::select::text_runs(&cmds, m);
    Layout {
        size: Size::new(w.min(opts.max_width), h),
        cmds,
        links,
        texts,
    }
}

/// Gives every loaded `<img>` its used size (CSS, then the attributes, then
/// the intrinsic size; one given dimension keeps the aspect ratio) and makes
/// it a sized box: inline images become inline-blocks so they wrap and
/// align like boxes. SVGs are rasterised here, at exactly the used size in
/// device px (the display scale is already folded into it).
fn size_images(node: &mut SNode, opts: &RenderOpts) {
    if let Some(mut img) = node.img.take() {
        let attr = |a: &Option<String>| -> Option<f32> {
            let a = a.as_deref()?.trim();
            if let Some(p) = a.strip_suffix('%') {
                return Some(p.trim().parse::<f32>().ok()? / 100.0 * opts.max_width);
            }
            let n = a
                .strip_suffix("px")
                .unwrap_or(a)
                .trim()
                .parse::<f32>()
                .ok()?;
            Some(n * opts.scale)
        };
        let k = opts.scale * img.density;
        let (iw, ih) = img.image.intrinsic_size();
        let (iw, ih) = (iw * k, ih * k);
        // CSS px lengths follow the display scale like the attributes; `em`
        // and `%` already derive from scaled sizes.
        let css = |v: Option<f32>, abs: bool| v.map(|v| if abs { v * opts.scale } else { v });
        let w = css(node.style.width, node.style.size_abs[0]).or_else(|| attr(&img.attr_width));
        let h = css(node.style.height, node.style.size_abs[1]).or_else(|| attr(&img.attr_height));
        let (w, h) = match (w, h) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, w * ih / iw),
            (None, Some(h)) => (h * iw / ih, h),
            (None, None) => (iw, ih),
        };
        let svg = match &img.image {
            crate::images::ImageSource::Svg(s) => Some(s.clone()),
            crate::images::ImageSource::Pixels(_) => None,
        };
        let raster = svg.as_ref().and_then(|s| s.rasterize(w, h));
        // An SVG that will not rasterise renders nothing (like any other
        // undecodable image).
        if svg.is_none() || raster.is_some() {
            if let Some(px) = raster {
                img.image = crate::images::ImageSource::Pixels(std::sync::Arc::new(px));
                img.density = 1.0; // already rasterised at the used size
            }
            node.style.width = Some(w.max(0.0));
            node.style.height = Some(h.max(0.0));
            if node.style.display == Display::Inline {
                node.style.display = Display::InlineBlock;
            }
            node.img = Some(img);
        }
    }
    for c in &mut node.children {
        if let SChild::Node(b) = c {
            size_images(b, opts);
        }
    }
}

/// Collects the `<style>` blocks of the tree, in document order.
fn collect_style_rules(nodes: &[Node], out: &mut Vec<Rule>) {
    for n in nodes {
        match n {
            Node::Text(_) => {}
            Node::El(e) => {
                if e.tag == "style"
                    && let Some(Node::Text(css)) = e.children.first()
                {
                    out.extend(parse_stylesheet(css));
                }
                collect_style_rules(&e.children, out);
            }
        }
    }
}

/// The `TextStyle` a run of text with `style` is drawn with.
fn text_style(style: &Style) -> TextStyle {
    TextStyle {
        color: style.color,
        size_px: style.font_size,
        family: style.mono.then(|| "monospace".to_string()),
        bold: style.bold,
        italic: style.italic,
    }
}

/// The natural line height of a text run with `style`.
fn run_height(style: &Style, m: &mut dyn TextMeasure) -> f32 {
    style
        .line_height
        .unwrap_or_else(|| m.measure("x", &text_style(style)).h)
}

// ---- intrinsic (max-content) width ----------------------------------------------

/// The max-content width of `node`, including its margin/border/padding.
fn intrinsic(node: &SNode, m: &mut dyn TextMeasure) -> f32 {
    let extras = extras_w(node);
    let content = if let Some(w) = node.style.width {
        w
    } else {
        children_intrinsic(&node.children, &node.style, m)
    };
    let mut w = content + extras;
    if let Some(mw) = node.style.max_width {
        w = w.min(mw + extras);
    }
    w
}

fn extras_w(node: &SNode) -> f32 {
    let s = &node.style;
    s.margin[1] + s.margin[3] + s.border_width[1] + s.border_width[3] + s.padding[1] + s.padding[3]
}

fn children_intrinsic(children: &[SChild], style: &Style, m: &mut dyn TextMeasure) -> f32 {
    let mut block_max = 0.0f32;
    let mut inline_sum = 0.0f32;
    // Whether the inline run has content yet, and whether whitespace
    // follows it: a space between two pieces of content takes room, one at
    // the run's ends does not (layout drops it there).
    let mut started = false;
    let mut pending = false;
    let space = |st: &Style, m: &mut dyn TextMeasure| m.measure(" ", &text_style(st)).w;
    for c in children {
        match c {
            SChild::Node(b) if b.tag == "br" => {
                block_max = block_max.max(inline_sum);
                inline_sum = 0.0;
                started = false;
                pending = false;
            }
            SChild::Text(t) if style.pre => {
                inline_sum += text_intrinsic(t, style, m);
                started = true;
            }
            SChild::Text(t) => {
                let w = text_intrinsic(t, style, m);
                let lead = t.chars().next().is_some_and(is_html_ws);
                let trail = t.chars().next_back().is_some_and(is_html_ws);
                if w == 0.0 {
                    pending |= started && !t.is_empty();
                    continue;
                }
                if started && (lead || pending) {
                    inline_sum += space(style, m);
                }
                inline_sum += w;
                started = true;
                pending = trail;
            }
            SChild::Node(b) => match b.style.display {
                Display::None => {}
                Display::Block => {
                    block_max = block_max.max(inline_sum);
                    inline_sum = 0.0;
                    started = false;
                    pending = false;
                    block_max = block_max.max(intrinsic(b, m));
                }
                Display::Inline | Display::InlineBlock => {
                    if started && pending {
                        inline_sum += space(style, m);
                    }
                    inline_sum += intrinsic(b, m);
                    started = true;
                    pending = false;
                }
            },
        }
    }
    block_max.max(inline_sum)
}

fn text_intrinsic(text: &str, style: &Style, m: &mut dyn TextMeasure) -> f32 {
    if style.pre {
        text.split('\n')
            .map(|l| m.measure(l, &text_style(style)).w)
            .fold(0.0, f32::max)
    } else {
        let collapsed: String = collapse_ws(text);
        m.measure(&collapsed, &text_style(style)).w
    }
}

/// HTML whitespace collapsing for `white-space: normal` (`&nbsp;` is not
/// collapsible).
fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for c in s.chars() {
        if is_html_ws(c) {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(c);
        }
    }
    out
}

fn is_html_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

// ---- box layout -------------------------------------------------------------------

/// Lays out `node` as a block-level box with its outer top-left at `(x, y)`
/// and `avail_w` available for the margin box. Appends draw commands and
/// links; returns `(total width, total height)` including margins.
fn layout_node(
    node: &SNode,
    x: f32,
    y: f32,
    avail_w: f32,
    m: &mut dyn TextMeasure,
    out: &mut Vec<DrawCmd>,
    links: &mut Vec<(Rect, String)>,
) -> (f32, f32) {
    let s = &node.style;
    if s.display == Display::None {
        return (0.0, 0.0);
    }
    let mar = s.margin;
    let bw = s.border_width;
    let pad = s.padding;
    let box_x = x + mar[3];
    let box_y = y + mar[0];
    let extras_w = mar[1] + mar[3] + bw[1] + bw[3] + pad[1] + pad[3];
    let mut cw = s.width.unwrap_or(avail_w - extras_w).max(0.0);
    if let Some(mw) = s.max_width {
        cw = cw.min(mw);
    }
    // An inline-block without a width shrinks to its content (like CSS's
    // shrink-to-fit), so buttons and badges sit side by side.
    if s.display == Display::InlineBlock && s.width.is_none() && node.img.is_none() {
        cw = cw.min(children_intrinsic(&node.children, s, m));
    }
    let cx = box_x + bw[3] + pad[3];
    let cy = box_y + bw[0] + pad[0];
    let hang = node
        .marker
        .as_ref()
        .map(|mk| m.measure(mk, &text_style(s)).w);

    let mut tmp = Vec::new();
    let mut tmp_links = Vec::new();
    let content_h = layout_flow(
        &node.children,
        cx,
        cy,
        cw,
        node,
        hang,
        m,
        &mut tmp,
        &mut tmp_links,
    );
    let content_h = content_h.max(s.height.unwrap_or(0.0));
    // The border box: margins sit outside it (they are added to the size
    // returned below, not to what is painted).
    let box_w = cw + extras_w - mar[1] - mar[3];
    let box_h = content_h + pad[0] + pad[2] + bw[0] + bw[2];

    if let Some(bg) = s.background {
        out.push(DrawCmd::Rect {
            rect: Rect::new(box_x, box_y, box_w, box_h),
            color: bg,
            radius: s.border_radius,
        });
    }
    push_borders(s, box_x, box_y, box_w, box_h, out);
    if let Some(img) = &node.img
        && let Some(pixels) = img.image.pixels()
    {
        out.push(DrawCmd::Image {
            rect: Rect::new(cx, cy, cw, content_h),
            image: pixels.clone(),
            opacity: 1.0,
        });
    }
    out.extend(tmp);
    links.extend(tmp_links);

    (box_w + mar[1] + mar[3], box_h + mar[0] + mar[2])
}

/// Draws the four border sides (solid ones only).
fn push_borders(s: &Style, x: f32, y: f32, w: f32, h: f32, out: &mut Vec<DrawCmd>) {
    let bw = s.border_width;
    let sides = [
        (0, x, y, w, bw[0]),
        (1, x + w - bw[1], y, bw[1], h),
        (2, x, y + h - bw[2], w, bw[2]),
        (3, x, y, bw[3], h),
    ];
    for (i, sx, sy, sw, sh) in sides {
        if bw[i] > 0.0
            && s.border_solid[i]
            && let Some(c) = s.border_color[i]
        {
            out.push(DrawCmd::Rect {
                rect: Rect::new(sx, sy, sw, sh),
                color: c,
                radius: 0.0,
            });
        }
    }
}

/// Lays out the children of a block box in block flow, starting at `(cx, cy)`
/// with content width `cw`. `hang` is the `<li>` marker's hanging indent.
/// Returns the content height.
#[allow(clippy::too_many_arguments)]
fn layout_flow(
    children: &[SChild],
    cx: f32,
    cy: f32,
    cw: f32,
    parent: &SNode,
    hang: Option<f32>,
    m: &mut dyn TextMeasure,
    out: &mut Vec<DrawCmd>,
    links: &mut Vec<(Rect, String)>,
) -> f32 {
    let mut y = cy;
    let mut inline: Vec<InlineItem> = Vec::new();
    if let Some(marker) = &parent.marker {
        inline.push(InlineItem::Word {
            text: marker.clone(),
            space_before: false,
            style: &parent.style,
            href: None,
        });
    }
    for c in children {
        match c {
            SChild::Text(t) => collect_text(t, &parent.style, None, &mut inline),
            SChild::Node(b) => match b.style.display {
                Display::None => {}
                Display::Block => {
                    let h = flush_inline(
                        &mut inline,
                        cx,
                        y,
                        cw,
                        &parent.style,
                        hang,
                        m,
                        out,
                        links,
                        false,
                    );
                    y += h;
                    let (_, bh) = layout_node(b, cx, y, cw, m, out, links);
                    y += bh;
                }
                Display::Inline | Display::InlineBlock => {
                    collect_node(b, None, &mut inline);
                }
            },
        }
    }
    y += flush_inline(
        &mut inline,
        cx,
        y,
        cw,
        &parent.style,
        hang,
        m,
        out,
        links,
        false,
    );
    y - cy
}

// ---- inline content ------------------------------------------------------------------

/// One piece of inline content.
enum InlineItem<'a> {
    /// A word (or pre chunk) with its style, optional link and background.
    Word {
        text: String,
        space_before: bool,
        style: &'a Style,
        href: Option<&'a str>,
    },
    /// Collapsible whitespace at the end of a text run: the next word, in
    /// whichever element it sits, takes a space before it (`A <b>word</b>`).
    Space,
    /// A hard line break (`<br>`, or `\n` in `pre`).
    Newline,
    /// An inline-block box (with the link it sits in, if any).
    Box(&'a SNode, Option<&'a str>),
}

/// Where to break `word`, wider than a line, so that its first part fits
/// `room`: after the last separator (`/`, `\\`, `-`, `_`, `.`, `,`, `?`, `&`,
/// `=`) that fits, else after the last character that fits; at least one
/// character. A byte index on a character boundary, short of the end.
fn break_point(word: &str, room: f32, ts: &TextStyle, m: &mut dyn TextMeasure) -> usize {
    let mut fit = 0; // the longest prefix that fits
    let mut sep = 0; // the longest such prefix ending in a separator
    for (i, c) in word.char_indices() {
        let end = i + c.len_utf8();
        if end >= word.len() || m.measure(&word[..end], ts).w > room + 0.001 {
            break;
        }
        fit = end;
        if matches!(c, '/' | '\\' | '-' | '_' | '.' | ',' | '?' | '&' | '=') {
            sep = end;
        }
    }
    if sep > 0 {
        sep
    } else if fit > 0 {
        fit
    } else {
        word.chars().next().map_or(word.len(), char::len_utf8)
    }
}

/// Splits text into words/newlines according to the white-space mode.
enum Tok {
    Word(String, bool),
    Newline,
}

fn tokenize(text: &str, pre: bool) -> Vec<Tok> {
    let mut toks = Vec::new();
    if pre {
        // Each line becomes chunks of (leading spaces + word); a newline is
        // a hard break.
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                toks.push(Tok::Newline);
            }
            let mut rest = line;
            while !rest.is_empty() {
                // Byte lengths: the text may hold multi-byte characters.
                let spaces = rest.len() - rest.trim_start_matches(' ').len();
                let after = &rest[spaces..];
                let word_len = after.find(' ').unwrap_or(after.len());
                if spaces + word_len == 0 {
                    break;
                }
                let end = spaces + word_len;
                toks.push(Tok::Word(rest[..end].to_string(), false));
                rest = &rest[end..];
            }
        }
        toks
    } else {
        let mut word = String::new();
        let mut space_before = false;
        for c in text.chars() {
            if is_html_ws(c) {
                if !word.is_empty() {
                    toks.push(Tok::Word(std::mem::take(&mut word), space_before));
                    word = String::new();
                }
                space_before = true;
            } else {
                word.push(c);
            }
        }
        if !word.is_empty() {
            toks.push(Tok::Word(word, space_before));
        }
        toks
    }
}

/// Adds the text of a text node to the inline run.
fn collect_text<'a>(
    text: &str,
    style: &'a Style,
    href: Option<&'a str>,
    out: &mut Vec<InlineItem<'a>>,
) {
    for tok in tokenize(text, style.pre) {
        match tok {
            Tok::Word(w, sp) => out.push(InlineItem::Word {
                text: w,
                space_before: sp,
                style,
                href,
            }),
            Tok::Newline => out.push(InlineItem::Newline),
        }
    }
    // The space after the last word (or a text of nothing else) belongs to
    // whatever comes next.
    if !style.pre && text.chars().next_back().is_some_and(is_html_ws) {
        out.push(InlineItem::Space);
    }
}

/// Adds an inline element's content to the run (recursing into inline
/// children, keeping the nearest `href`).
fn collect_node<'a>(node: &'a SNode, parent_href: Option<&'a str>, out: &mut Vec<InlineItem<'a>>) {
    let href = node.href.as_deref().or(parent_href);
    if node.tag == "br" {
        out.push(InlineItem::Newline);
        return;
    }
    if node.style.display == Display::InlineBlock {
        out.push(InlineItem::Box(node, href));
        return;
    }
    for c in &node.children {
        match c {
            SChild::Text(t) => collect_text(t, &node.style, href, out),
            SChild::Node(b) => {
                if b.tag == "br" {
                    out.push(InlineItem::Newline);
                } else {
                    collect_node(b, href, out);
                }
            }
        }
    }
}

/// One placed item on a line: a word, or a pre-rendered inline-block box.
enum Placed<'a> {
    Word {
        x: f32,
        w: f32,
        h: f32,
        text: String,
        style: &'a Style,
        href: Option<String>,
    },
    Box {
        cmds: Vec<DrawCmd>,
        links: Vec<(Rect, String)>,
    },
}

/// Draws one finished line box and advances `line_y` past it. `force` also
/// emits an empty line (one line height) when nothing was placed.
#[allow(clippy::too_many_arguments)]
fn flush_line<'a>(
    placed: &mut Vec<Placed<'a>>,
    line_y: &mut f32,
    line_h: &mut f32,
    line_x: &mut f32,
    line_has: &mut bool,
    x: f32,
    hang: Option<f32>,
    force: bool,
    fallback: &Style,
    m: &mut dyn TextMeasure,
    out: &mut Vec<DrawCmd>,
    links: &mut Vec<(Rect, String)>,
) {
    if placed.is_empty() && !*line_has {
        if force {
            *line_y += run_height(fallback, m);
            *line_x = x + hang.unwrap_or(0.0);
        }
        return;
    }
    for p in placed.drain(..) {
        match p {
            Placed::Box {
                cmds,
                links: box_links,
                ..
            } => {
                out.extend(cmds);
                links.extend(box_links);
            }
            Placed::Word {
                x,
                w,
                h,
                text,
                style,
                href,
            } => {
                let iy = *line_y + (*line_h - h) / 2.0;
                // A block's own text sits on the block's background already;
                // only inline elements (`code`, `span`, ...) paint one per word.
                if let Some(bg) = style.background
                    && !std::ptr::eq(style, fallback)
                {
                    out.push(DrawCmd::Rect {
                        rect: Rect::new(x, *line_y, w, *line_h),
                        color: bg,
                        radius: 0.0,
                    });
                }
                out.push(DrawCmd::Text {
                    origin: Point::new(x, iy),
                    text,
                    style: text_style(style),
                });
                if style.underline {
                    let ul = (style.font_size / 12.0).max(1.0);
                    out.push(DrawCmd::Rect {
                        rect: Rect::new(x, iy + h - ul - 1.0, w, ul),
                        color: style.color,
                        radius: 0.0,
                    });
                }
                if let Some(href) = href {
                    links.push((Rect::new(x, *line_y, w, *line_h), href));
                }
            }
        }
    }
    *line_y += *line_h;
    *line_h = 0.0;
    *line_x = x + hang.unwrap_or(0.0);
    *line_has = false;
}

/// Lays out a run of inline items into line boxes starting at `(x, y)` with
/// width `cw`. `hang` is the extra indent of lines after the first (the
/// `<li>` marker); `fallback` gives the line height of empty lines. Returns
/// the height used.
#[allow(clippy::too_many_arguments)]
fn flush_inline(
    items: &mut Vec<InlineItem<'_>>,
    x: f32,
    y: f32,
    cw: f32,
    fallback: &Style,
    hang: Option<f32>,
    m: &mut dyn TextMeasure,
    out: &mut Vec<DrawCmd>,
    links: &mut Vec<(Rect, String)>,
    final_flush: bool,
) -> f32 {
    if items.is_empty() {
        return 0.0;
    }
    let mut line_y = y;
    let mut line_x = x;
    let mut line_h: f32 = 0.0;
    let mut placed: Vec<Placed> = Vec::new();
    let mut line_has = false;
    let right = x + cw;

    let mut pending_space = false;
    for item in items.drain(..) {
        match item {
            InlineItem::Space => pending_space = true,
            InlineItem::Newline => {
                pending_space = false;
                flush_line(
                    &mut placed,
                    &mut line_y,
                    &mut line_h,
                    &mut line_x,
                    &mut line_has,
                    x,
                    hang,
                    true,
                    fallback,
                    m,
                    out,
                    links,
                );
            }
            InlineItem::Box(node, href) => {
                // Lay the inline-block out at the current position; wrap
                // first if it does not fit the rest of the line (at its
                // natural width: it would otherwise shrink into the gap).
                if line_has && line_x + intrinsic(node, m) > right + 0.001 {
                    flush_line(
                        &mut placed,
                        &mut line_y,
                        &mut line_h,
                        &mut line_x,
                        &mut line_has,
                        x,
                        hang,
                        true,
                        fallback,
                        m,
                        out,
                        links,
                    );
                }
                let avail = (right - line_x).max(0.0);
                let mut tmp = Vec::new();
                let mut tmp_links = Vec::new();
                let (bw, bh) =
                    layout_node(node, line_x, line_y, avail, m, &mut tmp, &mut tmp_links);
                if line_has && line_x + bw > right + 0.001 {
                    flush_line(
                        &mut placed,
                        &mut line_y,
                        &mut line_h,
                        &mut line_x,
                        &mut line_has,
                        x,
                        hang,
                        true,
                        fallback,
                        m,
                        out,
                        links,
                    );
                    tmp.clear();
                    tmp_links.clear();
                    let (bw, bh) = layout_node(
                        node,
                        line_x,
                        line_y,
                        (right - line_x).max(0.0),
                        m,
                        &mut tmp,
                        &mut tmp_links,
                    );
                    if let Some(h) = href {
                        tmp_links.push((Rect::new(line_x, line_y, bw, bh), h.to_owned()));
                    }
                    placed.push(Placed::Box {
                        cmds: std::mem::take(&mut tmp),
                        links: std::mem::take(&mut tmp_links),
                    });
                    line_h = line_h.max(bh);
                } else {
                    if let Some(h) = href {
                        tmp_links.push((Rect::new(line_x, line_y, bw, bh), h.to_owned()));
                    }
                    placed.push(Placed::Box {
                        cmds: std::mem::take(&mut tmp),
                        links: std::mem::take(&mut tmp_links),
                    });
                    line_h = line_h.max(bh);
                    line_x += bw;
                    line_has = true;
                }
            }
            InlineItem::Word {
                text,
                space_before,
                style,
                href,
            } => {
                let ts = text_style(style);
                let mut text = text;
                let mut size = m.measure(&text, &ts);
                // A word wider than a whole line (a long path or URL) breaks
                // across lines, like CSS `overflow-wrap: break-word`: after a
                // `/` or other separator where one fits, else anywhere.
                while style.wrap && size.w > cw + 0.001 && text.chars().count() > 1 {
                    if line_has {
                        flush_line(
                            &mut placed,
                            &mut line_y,
                            &mut line_h,
                            &mut line_x,
                            &mut line_has,
                            x,
                            hang,
                            true,
                            fallback,
                            m,
                            out,
                            links,
                        );
                    }
                    let room = (right - line_x).max(0.0);
                    let cut = break_point(&text, room, &ts, m);
                    let rest = text.split_off(cut);
                    let w = m.measure(&text, &ts).w;
                    placed.push(Placed::Word {
                        x: line_x,
                        w,
                        h: size.h,
                        text,
                        style,
                        href: href.map(str::to_owned),
                    });
                    line_x += w;
                    line_h = line_h.max(run_height(style, m));
                    line_has = true;
                    pending_space = false;
                    text = rest;
                    size = m.measure(&text, &ts);
                }
                let mut space_w = 0.0;
                let space_before = space_before || std::mem::take(&mut pending_space);
                if space_before && line_has {
                    space_w = m.measure(" ", &ts).w;
                }
                if style.wrap && line_has && line_x + space_w + size.w > right + 0.001 {
                    flush_line(
                        &mut placed,
                        &mut line_y,
                        &mut line_h,
                        &mut line_x,
                        &mut line_has,
                        x,
                        hang,
                        true,
                        fallback,
                        m,
                        out,
                        links,
                    );
                    // Drop the space at a line start (normal mode).
                    if !style.pre {
                        space_w = 0.0;
                    }
                }
                placed.push(Placed::Word {
                    x: line_x + space_w,
                    w: size.w,
                    h: size.h,
                    text,
                    style,
                    href: href.map(str::to_owned),
                });
                line_x += space_w + size.w;
                line_h = line_h.max(run_height(style, m));
                line_has = true;
            }
        }
    }
    flush_line(
        &mut placed,
        &mut line_y,
        &mut line_h,
        &mut line_x,
        &mut line_has,
        x,
        hang,
        final_flush,
        fallback,
        m,
        out,
        links,
    );
    line_y - y
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_style::Rgba;
    use hl_ui::MonoMeasure;

    #[test]
    fn pre_text_with_multibyte_characters_tokenizes() {
        // Non-breaking spaces, accents and CJK next to ASCII spaces.
        let toks = tokenize("a\u{a0}b  \u{e9}x \u{4f60}\u{597d}", true);
        let words: Vec<String> = toks
            .into_iter()
            .filter_map(|t| match t {
                Tok::Word(w, _) => Some(w),
                Tok::Newline => None,
            })
            .collect();
        assert_eq!(words, ["a\u{a0}b", "  \u{e9}x", " \u{4f60}\u{597d}"]);
        let _ = render_str("<pre>\u{a0}x  y\u{a0}</pre>", 200.0);
    }

    fn render_str(src: &str, max_width: f32) -> Layout {
        let opts = RenderOpts {
            max_width,
            ..RenderOpts::default()
        };
        render(src, &opts, &mut MonoMeasure)
    }

    fn texts(l: &Layout) -> Vec<String> {
        l.cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn rects(l: &Layout) -> Vec<(Rect, Rgba)> {
        l.cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Rect { rect, color, .. } => Some((*rect, *color)),
                _ => None,
            })
            .collect()
    }

    // MonoMeasure: char width = 0.6 * size (size 14 → 8.4), line = 17.5.

    #[test]
    fn simple_paragraph() {
        let l = render_str("<p>hello world</p>", 320.0);
        assert_eq!(texts(&l), ["hello", "world"]);
        // width: 11 chars * 8.4 = 92.4; height: p margin 0.5em*14=7 top+bottom
        // plus one line 17.5 → 7 + 17.5 + 7 = 31.5
        assert!((l.size.w - 92.4).abs() < 0.01, "{}", l.size.w);
        assert!((l.size.h - 31.5).abs() < 0.01, "{}", l.size.h);
        // Text origins: first word at (0, 7).
        match &l.cmds[0] {
            DrawCmd::Text { origin, .. } => {
                assert!((origin.x - 0.0).abs() < 0.01);
                assert!((origin.y - 7.0).abs() < 0.01);
            }
            c => panic!("{c:?}"),
        }
    }

    /// The px size of each drawn word.
    fn word_sizes(l: &Layout) -> Vec<f32> {
        l.cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { style, .. } => Some(style.size_px),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn an_html_font_size_in_px_follows_the_scale_and_sets_rem() {
        // `html { font-size: 16px }` is 16 DIPs: 32 device px at scale 2,
        // and `1rem` / `1.5rem` below it follow that, not the host's font.
        let opts = RenderOpts {
            scale: 2.0,
            ..RenderOpts::default()
        };
        let l = render(
            "<style>html { font-size: 16px } h1 { font-size: 1.5rem }</style><p>a</p><h1>b</h1>",
            &opts,
            &mut MonoMeasure,
        );
        assert_eq!(word_sizes(&l), [32.0, 48.0]);
    }

    /// The x origin of each drawn word.
    fn word_xs(l: &Layout) -> Vec<(String, f32)> {
        l.cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { origin, text, .. } => Some((text.clone(), origin.x)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_space_before_and_after_an_inline_element_stays() {
        // MonoMeasure: 8.4 per char, so "A" + space puts "bc" at 16.8, and
        // after "bc" (2 chars) a space puts "d" at 16.8 + 16.8 + 8.4.
        let l = render_str("<p>A <b>bc</b> d</p>", 320.0);
        let w = word_xs(&l);
        assert_eq!(texts(&l), ["A", "bc", "d"]);
        assert!((w[1].1 - 16.8).abs() < 0.01, "{w:?}");
        assert!((w[2].1 - 42.0).abs() < 0.01, "{w:?}");
        // Whitespace alone between two elements counts too, and none at all
        // glues them.
        let l = render_str("<p><b>a</b> <i>b</i><u>c</u></p>", 320.0);
        let w = word_xs(&l);
        assert!((w[1].1 - 16.8).abs() < 0.01, "{w:?}");
        assert!((w[2].1 - 25.2).abs() < 0.01, "{w:?}");
    }

    #[test]
    fn wrapping_at_max_width() {
        // 10 chars per 84px; max_width 100 → wraps after "aa bb" (2*8.4*... )
        let l = render_str("<div>aa bb cc dd ee ff gg hh</div>", 100.0);
        let ts = texts(&l);
        // words are 2 chars = 16.8px + space 8.4; line fits 100px:
        // aa(16.8) sp bb(16.8) = 41.4... let's just count lines by y origins
        let ys: Vec<(f32, String)> = l
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { origin, text, .. } => Some((origin.y, text.clone())),
                _ => None,
            })
            .collect();
        let lines: std::collections::BTreeSet<u32> = ys.iter().map(|(y, _)| y.to_bits()).collect();
        // each line: x resets to 0; count distinct y
        assert!(lines.len() >= 2, "{ys:?}");
        // intrinsic width exceeds 100 → box is 100 wide
        assert!((l.size.w - 100.0).abs() < 0.01, "{}", l.size.w);
        assert_eq!(ts.len(), 8);
    }

    #[test]
    fn a_word_wider_than_the_line_breaks_after_a_separator_or_anywhere() {
        // 8.4px a character: a 100px line fits 11.
        let lines = |src: &str| {
            let l = render_str(src, 100.0);
            let mut by_y: Vec<(f32, String)> = Vec::new();
            for c in &l.cmds {
                if let DrawCmd::Text { origin, text, .. } = c {
                    match by_y.last_mut() {
                        Some((y, s)) if (*y - origin.y).abs() < 0.01 => s.push_str(text),
                        _ => by_y.push((origin.y, text.clone())),
                    }
                }
            }
            assert!(l.size.w <= 100.0 + 0.01, "{}", l.size.w);
            by_y.into_iter().map(|(_, s)| s).collect::<Vec<_>>()
        };
        assert_eq!(
            lines("<div>in /aaaa/bbbb/cccc/dddd</div>"),
            ["in", "/aaaa/bbbb/", "cccc/dddd"]
        );
        assert_eq!(
            lines(&format!("<div>{}</div>", "x".repeat(25))),
            ["x".repeat(11), "x".repeat(11), "xxx".to_string()]
        );
        // A word that fits a line still moves whole to the next.
        assert_eq!(
            lines("<div>aaaaaa bbbbbbbbb</div>"),
            ["aaaaaa", "bbbbbbbbb"]
        );
    }

    #[test]
    fn inline_blocks_shrink_to_their_content_and_sit_side_by_side() {
        let l = render_str(
            "<p><a href=\"x\" style=\"display:inline-block;padding:0 4px\">ab</a>\
             <a href=\"y\" style=\"display:inline-block;padding:0 4px\">cd</a></p>",
            320.0,
        );
        let xs: Vec<f32> = l
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { text, origin, .. } if text == "ab" || text == "cd" => {
                    Some(origin.x)
                }
                _ => None,
            })
            .collect();
        assert_eq!(xs.len(), 2, "{:?}", l.cmds);
        // "ab" box: 4 + 2 chars + 4 wide; "cd" starts right after it.
        assert!((xs[1] - xs[0] - (2.0 * 8.4 + 8.0)).abs() < 1.5, "{xs:?}");
        assert_eq!(l.links.len(), 2);
        assert!(l.links[0].0.w < 40.0, "{:?}", l.links);
    }

    #[test]
    fn a_blocks_text_does_not_repaint_the_blocks_background() {
        let l = render_str(
            "<div style=\"background-color:#00ff00\">a b <span style=\"background-color:#0000ff\">c</span></div>",
            320.0,
        );
        let fills = |r: u8, g: u8, b: u8| {
            l.cmds
                .iter()
                .filter(|c| matches!(c, DrawCmd::Rect { color, .. } if *color == Rgba::new(r, g, b, 255)))
                .count()
        };
        assert_eq!(fills(0, 255, 0), 1, "{:?}", l.cmds);
        assert_eq!(fills(0, 0, 255), 1, "{:?}", l.cmds);
    }

    #[test]
    fn inline_blocks_with_margins_and_several_words_share_a_line() {
        let html = "<style>.opt { display: inline-block; padding: 1px 8px; \
                    border: 1px solid #cccccc; margin-right: 6px }</style>\
                    <div><a class=\"opt\" href=\"a\">Model: Opus</a>\
                    <a class=\"opt\" href=\"b\">Effort: High</a></div>";
        let l = render_str(html, 400.0);
        let ys: Vec<f32> = l
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { origin, .. } => Some(origin.y),
                _ => None,
            })
            .collect();
        assert_eq!(ys.len(), 4, "{:?}", l.cmds);
        assert!(ys.iter().all(|y| (*y - ys[0]).abs() < 0.01), "{ys:?}");
    }

    #[test]
    fn an_inline_block_that_does_not_fit_moves_to_the_next_line_whole() {
        // 10 + 11 chars of 8.4px: the second box does not fit beside the first
        // in 150px, so it wraps as a whole instead of wrapping its words.
        let html = "<div><span style=\"display:inline-block\">aaaa bbbbb</span>\
                    <span style=\"display:inline-block\">cccc dddddd</span></div>";
        let l = render_str(html, 150.0);
        let pos: Vec<(String, f32, f32)> = l
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { text, origin, .. } => Some((text.clone(), origin.x, origin.y)),
                _ => None,
            })
            .collect();
        assert_eq!(pos.len(), 4, "{pos:?}");
        assert_eq!(pos[2].1, 0.0, "{pos:?}");
        assert!((pos[2].2 - pos[3].2).abs() < 0.01, "{pos:?}");
        assert!(pos[2].2 > pos[0].2, "{pos:?}");
    }

    #[test]
    fn a_margin_is_outside_the_painted_box() {
        let l = render_str(
            "<div style=\"background-color:#00ff00; margin: 0 10px; width: 50px\">x</div>",
            320.0,
        );
        let rect = l
            .cmds
            .iter()
            .find_map(|c| match c {
                DrawCmd::Rect { rect, color, .. } if *color == Rgba::new(0, 255, 0, 255) => {
                    Some(*rect)
                }
                _ => None,
            })
            .unwrap();
        assert!(
            (rect.x - 10.0).abs() < 0.01 && (rect.w - 50.0).abs() < 0.01,
            "{rect:?}"
        );
        assert!((l.size.w - 70.0).abs() < 0.01, "{}", l.size.w);
    }

    #[test]
    fn shrink_wrap_when_content_is_narrow() {
        let l = render_str("<div>hi</div>", 320.0);
        assert!((l.size.w - 2.0 * 8.4).abs() < 0.01, "{}", l.size.w);
    }

    /// Lines separated by `<br>` are as wide as the widest one, not as all
    /// of them in a row.
    #[test]
    fn a_line_break_ends_the_measured_line() {
        let l = render_str("<span>abc</span><br><span>de</span><br>fghij", 320.0);
        assert!((l.size.w - 5.0 * 8.4).abs() < 0.01, "{}", l.size.w);
    }

    #[test]
    fn bold_italic_underline_and_color() {
        let l = render_str(
            "<p><b>bold</b> <i>it</i> <u>u</u> <span style=\"color:#ff0000\">red</span></p>",
            320.0,
        );
        let cmds: Vec<&DrawCmd> = l.cmds.iter().collect();
        let b = cmds.iter().find_map(|c| match c {
            DrawCmd::Text { text, style, .. } if text == "bold" => Some(style.clone()),
            _ => None,
        });
        assert!(b.unwrap().bold);
        let red = cmds.iter().find_map(|c| match c {
            DrawCmd::Text { text, style, .. } if text == "red" => Some(style.clone()),
            _ => None,
        });
        assert_eq!(red.unwrap().color, Rgba::rgb(255, 0, 0));
        // underline draws a rect under "u"
        let u = cmds.iter().find_map(|c| match c {
            DrawCmd::Text {
                text,
                origin,
                style,
                ..
            } if text == "u" => Some((origin, style.clone())),
            _ => None,
        });
        let (origin, _style) = u.unwrap();
        assert!(rects(&l).iter().any(|(r, _)| {
            r.x == origin.x && r.y >= origin.y && r.y <= origin.y + 17.5 && (r.w - 8.4).abs() < 0.01
        }));
    }

    #[test]
    fn links_are_recorded_and_hit_tested() {
        let l = render_str(
            "<p>see <a href=\"https://example.com\">the docs</a> now</p>",
            320.0,
        );
        assert_eq!(l.links.len(), 2); // "the" and "docs"
        let href = l.link_at(Point::new(l.links[0].0.x + 1.0, l.links[0].0.y + 1.0));
        assert_eq!(href, Some("https://example.com"));
        assert_eq!(l.link_at(Point::new(0.0, 0.0)), None);
        assert_eq!(l.links[0].1, "https://example.com");
    }

    #[test]
    fn display_none_hides_subtree() {
        let l = render_str(
            "<div>a<span style=\"display:none\">hidden<b>x</b></span>b</div>",
            320.0,
        );
        let ts = texts(&l);
        assert!(ts.contains(&"a".to_string()));
        assert!(ts.contains(&"b".to_string()));
        assert!(!ts.iter().any(|t| t.contains("hidden") || t.contains('x')));
        assert!(l.cmds.iter().all(|c| match c {
            DrawCmd::Text { text, .. } => !text.contains("hidden"),
            _ => true,
        }));
    }

    #[test]
    fn head_style_not_rendered() {
        let l = render_str(
            "<html><head><style>body { color: red }</style></head><body><p>x</p></body></html>",
            320.0,
        );
        let ts = texts(&l);
        assert_eq!(ts, ["x"]);
    }

    #[test]
    fn style_block_applies() {
        let l = render_str(
            "<style>.big { font-size: 28px; color: #00ff00 }</style><p><span class=\"big\">B</span></p>",
            320.0,
        );
        let big = l.cmds.iter().find_map(|c| match c {
            DrawCmd::Text { text, style, .. } if text == "B" => Some(style.clone()),
            _ => None,
        });
        let st = big.unwrap();
        assert_eq!(st.size_px, 28.0);
        assert_eq!(st.color, Rgba::rgb(0, 255, 0));
    }

    #[test]
    fn blocks_stack_and_padding_border_bg() {
        let l = render_str(
            "<div style=\"background-color:#101010; padding:4px; border:2px solid #ff0000\"><p>a</p><p>b</p></div>",
            320.0,
        );
        // bg rect first, then 4 border rects, then texts
        let rs = rects(&l);
        assert!(
            (rs[0].0.w - (8.4 + 8.0 + 4.0)).abs() < 0.01,
            "{:?}",
            rs[0].0.w
        ); // content + padding + border
        assert_eq!(rs[0].1, Rgba::from_hex("#101010").unwrap());
        assert_eq!(rs[0].0.x, 0.0);
        // border rects are red
        assert!(rs[1..5].iter().all(|(_, c)| *c == Rgba::rgb(255, 0, 0)));
        let ts = texts(&l);
        assert_eq!(ts, ["a", "b"]);
        // second line is below the first by 17.5 + p margins
        let ys: Vec<f32> = l
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { origin, .. } => Some(origin.y),
                _ => None,
            })
            .collect();
        assert!(ys[1] > ys[0]);
    }

    #[test]
    fn pre_preserves_whitespace_and_newlines() {
        let l = render_str("<pre>  a\n  b</pre>", 320.0);
        let ts = texts(&l);
        assert_eq!(ts, ["  a", "  b"]);
        // two lines
        let ys: Vec<f32> = l
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { origin, .. } => Some(origin.y),
                _ => None,
            })
            .collect();
        assert_eq!(ys.len(), 2);
        assert!((ys[1] - ys[0] - 17.5).abs() < 0.01);
    }

    #[test]
    fn br_forces_line_break() {
        let l = render_str("<div>a<br>b</div>", 320.0);
        let ys: Vec<(f32, String)> = l
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { origin, text, .. } => Some((origin.y, text.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(ys.len(), 2);
        assert!((ys[1].0 - ys[0].0 - 17.5).abs() < 0.01, "{ys:?}");
    }

    #[test]
    fn lists_have_markers() {
        let l = render_str(
            "<ul><li>one</li><li>two</li></ul><ol><li>x</li></ol>",
            320.0,
        );
        let ts = texts(&l);
        assert!(ts.contains(&"• ".to_string()), "{ts:?}");
        assert!(ts.contains(&"1. ".to_string()), "{ts:?}");
        assert!(ts.contains(&"one".to_string()) && ts.contains(&"two".to_string()));
    }

    #[test]
    fn headings_are_bigger_and_bold() {
        let l = render_str("<h1>T</h1>", 320.0);
        let t = l.cmds.iter().find_map(|c| match c {
            DrawCmd::Text { text, style, .. } if text == "T" => Some(style.clone()),
            _ => None,
        });
        let st = t.unwrap();
        assert!(st.bold);
        assert!((st.size_px - 1.7 * 14.0).abs() < 0.01);
    }

    #[test]
    fn width_and_max_width_on_blocks() {
        let l = render_str("<div style=\"width:100px\"><p>hello</p></div>", 320.0);
        assert!((l.size.w - 100.0).abs() < 0.01, "{}", l.size.w);
        let l = render_str("<div style=\"max-width:50px\">hello world foo</div>", 320.0);
        assert!(l.size.w <= 50.0 + 0.01, "{}", l.size.w);
        let ts = texts(&l);
        assert!(ts.len() >= 2, "{ts:?}"); // wrapped
    }

    #[test]
    fn vars_from_caller_and_color_mod() {
        let mut vars = HashMap::new();
        vars.insert("--fg".to_string(), "#123456".to_string());
        let opts = RenderOpts {
            max_width: 320.0,
            font_size: 14.0,
            scale: 1.0,
            variables: vars,
        };
        let l = render(
            "<style>html{--bg:#000000} p{color:var(--fg); background-color: color(var(--bg) alpha(0.5))}</style><p>x</p>",
            &opts,
            &mut MonoMeasure,
        );
        let p_text = l.cmds.iter().find_map(|c| match c {
            DrawCmd::Text { text, style, .. } if text == "x" => Some(style.clone()),
            _ => None,
        });
        assert_eq!(p_text.unwrap().color, Rgba::from_hex("#123456").unwrap());
        let (_, bg) = rects(&l).into_iter().next().unwrap();
        assert_eq!(bg, Rgba::new(0, 0, 0, 128));
    }

    #[test]
    fn inline_block() {
        let l = render_str(
            "<div>a<span style=\"display:inline-block; width:40px; background-color:#00ff00\">B</span>c</div>",
            320.0,
        );
        let ts = texts(&l);
        assert_eq!(ts, ["a", "B", "c"]);
        // bg rect of the inline-block: width 40
        assert!(
            rects(&l)
                .iter()
                .any(|(r, c)| (r.w - 40.0).abs() < 0.01 && *c == Rgba::rgb(0, 255, 0))
        );
    }

    #[test]
    fn entities_in_text() {
        let l = render_str("<p>a &amp; b &lt;tag&gt; &#65;</p>", 320.0);
        let ts = texts(&l);
        assert!(ts.contains(&"a".to_string()));
        assert!(ts.contains(&"&".to_string()));
        assert!(ts.contains(&"b".to_string()));
        assert!(ts.contains(&"<tag>".to_string()));
        assert!(ts.contains(&"A".to_string()));
    }

    #[test]
    fn line_height_property() {
        let l = render_str("<div style=\"line-height:40px\">a<br>b</div>", 320.0);
        let ys: Vec<f32> = l
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { origin, .. } => Some(origin.y),
                _ => None,
            })
            .collect();
        assert_eq!(ys.len(), 2);
        assert!((ys[1] - ys[0] - 40.0).abs() < 0.01, "{ys:?}");
    }

    #[test]
    fn unknown_tags_render_children() {
        let l = render_str("<table><tr><td>cell</td></tr></table>", 320.0);
        assert_eq!(texts(&l), ["cell"]);
    }

    use crate::images::tests::data_uri;

    fn images(l: &Layout) -> Vec<(Rect, u32)> {
        l.cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Image { rect, image, .. } => Some((*rect, image.width)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn unloadable_img_renders_nothing() {
        let l = render_str("<p>a<img src=\"res://Packages/x.png\">b</p>", 320.0);
        assert_eq!(texts(&l), ["a", "b"]);
        assert!(images(&l).is_empty());
    }

    #[test]
    fn img_uses_intrinsic_size_and_sits_inline() {
        let uri = data_uri(20, 10, [255, 0, 0, 255]);
        let l = render_str(&format!("<p>a<img src=\"{uri}\">b</p>"), 320.0);
        let im = images(&l);
        assert_eq!(im.len(), 1);
        let (r, w) = im[0];
        assert_eq!((r.w, r.h, w), (20.0, 10.0, 20));
        // "a" (8.4) comes first, the image starts right after it.
        assert!((r.x - 8.4).abs() < 0.01, "{r:?}");
        assert_eq!(texts(&l), ["a", "b"]);
        // The line is as wide as a + image + b.
        assert!((l.size.w - (8.4 + 20.0 + 8.4)).abs() < 0.01, "{}", l.size.w);
    }

    #[test]
    fn img_width_height_attributes_and_css() {
        let uri = data_uri(20, 10, [0, 255, 0, 255]);
        let r = |html: String| images(&render_str(&html, 320.0))[0].0;
        let a = r(format!("<img src=\"{uri}\" width=\"40\">"));
        assert_eq!((a.w, a.h), (40.0, 20.0), "one dimension keeps the aspect");
        let b = r(format!("<img src=\"{uri}\" height=\"30\">"));
        assert_eq!((b.w, b.h), (60.0, 30.0));
        let c = r(format!("<img src=\"{uri}\" width=\"5\" height=\"7px\">"));
        assert_eq!((c.w, c.h), (5.0, 7.0));
        let d = r(format!(
            "<img src=\"{uri}\" width=\"5\" style=\"width: 30px; height: 12px\">"
        ));
        assert_eq!((d.w, d.h), (30.0, 12.0), "CSS wins over attributes");
    }

    #[test]
    fn img_scale_applies_to_intrinsic_and_attributes() {
        let uri = data_uri(20, 10, [0, 0, 255, 255]);
        let opts = RenderOpts {
            scale: 2.0,
            ..RenderOpts::default()
        };
        let l = render(&format!("<img src=\"{uri}\">"), &opts, &mut MonoMeasure);
        assert_eq!(images(&l)[0].0.w, 40.0);
        let l = render(
            &format!("<img src=\"{uri}\" width=\"10\">"),
            &opts,
            &mut MonoMeasure,
        );
        assert_eq!(images(&l)[0].0.w, 20.0);
        // CSS px lengths follow the scale too; `em` does not (the font
        // size is already in device px).
        let l = render(
            &format!("<img src=\"{uri}\" style=\"width: 32px\">"),
            &opts,
            &mut MonoMeasure,
        );
        assert_eq!((images(&l)[0].0.w, images(&l)[0].0.h), (64.0, 32.0));
        let l = render(
            &format!("<img src=\"{uri}\" style=\"width: 8px; height: 5pt\">"),
            &opts,
            &mut MonoMeasure,
        );
        let r = images(&l)[0].0;
        assert_eq!(r.w, 16.0);
        assert!((r.h - 5.0 * 96.0 / 72.0 * 2.0).abs() < 1e-3);
        let l = render(
            &format!("<img src=\"{uri}\" style=\"width: 2em\">"),
            &opts,
            &mut MonoMeasure,
        );
        assert_eq!(images(&l)[0].0.w, 28.0, "2em of the 14px root font");
    }

    #[test]
    fn img_wraps_and_block_img_takes_a_line() {
        let uri = data_uri(60, 10, [1, 2, 3, 255]);
        // 60 + 60 does not fit in 100: the second image wraps below.
        let l = render_str(
            &format!("<div><img src=\"{uri}\"><img src=\"{uri}\"></div>"),
            100.0,
        );
        let im = images(&l);
        assert_eq!(im.len(), 2);
        assert_eq!(im[0].0.y, 0.0);
        assert_eq!(im[1].0.y, 10.0);
        assert_eq!(im[1].0.x, 0.0);
        assert_eq!(l.size.h, 20.0);
        let l = render_str(
            &format!("x<img style=\"display:block\" src=\"{uri}\">y"),
            200.0,
        );
        let (r, _) = images(&l)[0];
        assert!(r.y >= 17.0, "block image starts below the text line: {r:?}");
        assert!(l.size.h >= 17.5 + 10.0 + 17.5 - 0.01, "{}", l.size.h);
    }

    #[test]
    fn img_inside_a_link_is_clickable() {
        let uri = data_uri(16, 16, [9, 9, 9, 255]);
        let l = render_str(
            &format!("<a href=\"subl:go\"><img src=\"{uri}\"></a>"),
            320.0,
        );
        assert_eq!(l.link_at(Point::new(8.0, 8.0)), Some("subl:go"));
        assert_eq!(l.link_at(Point::new(40.0, 8.0)), None);
    }

    #[test]
    fn svg_img_rasterizes_at_the_used_size() {
        use crate::images::tests::{TINY_SVG, base64_encode};
        let uri = format!(
            "data:image/svg+xml;base64,{}",
            base64_encode(TINY_SVG.as_bytes())
        );
        // Intrinsic size 10x6 at scale 1.
        let l = render_str(&format!("<img src=\"{uri}\">"), 320.0);
        let im = images(&l);
        assert_eq!(im.len(), 1);
        assert_eq!((im[0].0.w, im[0].0.h, im[0].1), (10.0, 6.0, 10));
        // A CSS size rasterises at exactly that size in device px.
        let l = render_str(
            &format!("<img src=\"{uri}\" style=\"width: 40px; height: 12px\">"),
            320.0,
        );
        let im = images(&l);
        assert_eq!((im[0].0.w, im[0].0.h, im[0].1), (40.0, 12.0, 40));
        // One attribute dimension keeps the aspect ratio (10x6 -> 20x12).
        let l = render_str(&format!("<img src=\"{uri}\" width=\"20\">"), 320.0);
        let im = images(&l);
        assert_eq!((im[0].0.w, im[0].0.h, im[0].1), (20.0, 12.0, 20));
        // The display scale doubles the intrinsic size and the raster.
        let opts = RenderOpts {
            scale: 2.0,
            ..RenderOpts::default()
        };
        let l = render(&format!("<img src=\"{uri}\">"), &opts, &mut MonoMeasure);
        let im = images(&l);
        assert_eq!((im[0].0.w, im[0].0.h, im[0].1), (20.0, 12.0, 20));
    }

    #[test]
    fn link_at_outside_returns_none() {
        let l = render_str("<p><a href=\"subl:cmd\">x</a></p>", 320.0);
        assert_eq!(l.link_at(Point::new(500.0, 500.0)), None);
        assert_eq!(l.links.len(), 1);
    }
}
