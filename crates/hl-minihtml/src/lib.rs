//! minihtml: Hyperlime's renderer for Sublime Text's documented "minihtml"
//! subset (https://www.sublimetext.com/docs/minihtml.html), used for plugin
//! popups, phantoms, annotations and HTML sheets.
//!
//! [`render`] parses a forgiving HTML subset, applies the CSS subset from
//! `<style>` blocks and `style=""` attributes (tag / `.class` / `#id`
//! selectors with the descendant combinator, the cascade with specificity,
//! CSS variables and the `color()` mod function via
//! [`hl_syntax::parse_color`]), lays the result out with block flow and
//! word-wrapping (measured through [`hl_ui::TextMeasure`], so tests can use
//! [`hl_ui::MonoMeasure`]) and returns a [`Layout`]: `hl_ui` draw commands
//! positioned at `(0, 0)` plus the link rectangles.
//!
//! Supported tags: `html`, `head`, `body`, `style`, `div`, `p`, `span`,
//! `a` (`href`), `b`/`strong`, `i`/`em`, `u`, `big`, `small`, `h1`-`h6`,
//! `ul`/`ol`/`li`, `br`, `code`, `tt`, `var`, `pre`, `img`. Unknown tags
//! render their children. Supported entities: `&amp;` `&lt; &gt; &quot;`
//! `&apos;` `&nbsp;` `&#NN;` `&#xNN;`.
//!
//! `<img>` is parsed but not drawn: `hl-render` cannot draw image textures
//! yet (`DrawCmd::Texture` falls back to its tint), so images are skipped.
//!
//! Default styles are Hyperlime's own (the docs do not fix values): blocks
//! have no margin except `p`, headings, `pre` and lists (`0.5em 0`), lists
//! get `padding-left: 1.6em` and a marker per `<li>`, `a` is
//! `var(--bluish)` + underline, `code`/`tt`/`var`/`pre` use a monospace
//! family, `head`/`style`/`script`/`title` are `display: none`.

#![warn(missing_docs)]

mod css;
mod html;
mod layout;

pub use layout::{Layout, RenderOpts, render};

// Re-exported for callers that build styles or inspect the parsed DOM in
// tests.
pub use css::{Display, Style};
