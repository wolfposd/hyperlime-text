"""Hyperlime Agents: Markdown to minihtml (escaping is the point)."""

import unittest

from tests.support import agents

md = agents("markdown")


class MarkdownTests(unittest.TestCase):
    def test_raw_html_is_escaped_in_every_block_kind(self):
        src = ("<script>alert(1)</script>\n\n# <img src=x onerror=alert(1)>\n\n"
               "- <b>item</b>\n\n> <i>quoted</i>\n\n```\n<style>p{}</style>\n```")
        out = md.to_minihtml(src)
        for raw in ("<script", "<img", "<b>item", "<i>quoted", "<style"):
            self.assertNotIn(raw, out)
        self.assertIn("&lt;script&gt;alert(1)&lt;/script&gt;", out)
        self.assertIn("&lt;style&gt;p{}&lt;/style&gt;", out)

    def test_inline_code_is_escaped_and_not_formatted(self):
        out = md.to_minihtml("use `<b>x</b> **no**` now")
        self.assertIn("<code>&lt;b&gt;x&lt;/b&gt; **no**</code>", out)
        self.assertNotIn("<b>no</b>", out)

    def test_fenced_code_keeps_text_literal(self):
        out = md.to_minihtml("```python\nif a < b and c & d:\n    print('**x**')\n```\nafter")
        self.assertEqual(out, "<pre><code>if a &lt; b and c &amp; d:\n    print(&#x27;**x**&#x27;)"
                              "</code></pre><p>after</p>")

    def test_unclosed_fence_runs_to_the_end(self):
        out = md.to_minihtml("```\nline one\nline two")
        self.assertEqual(out, "<pre><code>line one\nline two</code></pre>")

    def test_tilde_fence_and_longer_closing_fence(self):
        out = md.to_minihtml("~~~\nx\n~~~~\nafter")
        self.assertEqual(out, "<pre><code>x</code></pre><p>after</p>")

    def test_headings(self):
        self.assertEqual(md.to_minihtml("# One"), "<h1>One</h1>")
        self.assertEqual(md.to_minihtml("### Three ###"), "<h3>Three</h3>")
        self.assertEqual(md.to_minihtml("######## deep"), "<p>######## deep</p>")

    def test_bullet_and_numbered_lists(self):
        self.assertEqual(md.to_minihtml("- a\n* b\n  continued\n+ c"),
                         "<ul><li>a</li><li>b continued</li><li>c</li></ul>")
        self.assertEqual(md.to_minihtml("1. one\n2) two"),
                         "<ol><li>one</li><li>two</li></ol>")

    def test_list_ends_at_paragraph_text(self):
        self.assertEqual(md.to_minihtml("- a\ntext"), "<ul><li>a</li></ul><p>text</p>")

    def test_emphasis(self):
        self.assertEqual(md.to_minihtml("**bold** and *it* and __b2__ and _i2_"),
                         "<p><b>bold</b> and <i>it</i> and <b>b2</b> and <i>i2</i></p>")

    def test_identifiers_are_not_emphasis(self):
        self.assertEqual(md.to_minihtml("snake_case_name and 2 * 3 * 4"),
                         "<p>snake_case_name and 2 * 3 * 4</p>")

    def test_links_allow_only_http_https_mailto(self):
        out = md.to_minihtml("[ok](https://example.com/a?x=1&y=2) "
                             "[bad](javascript:alert(1)) [mail](mailto:a@b.c)")
        self.assertIn('<a href="https://example.com/a?x=1&amp;y=2">ok</a>', out)
        self.assertIn('<a href="mailto:a@b.c">mail</a>', out)
        self.assertNotIn("<a href=\"javascript", out)
        self.assertIn("[bad](javascript:alert(1))", out)

    def test_quote_in_link_target_cannot_break_the_attribute(self):
        out = md.to_minihtml('[x](https://a.example/"onmouseover=alert(1))')
        # The quote ends the link target: the rest is escaped text, not attributes.
        self.assertNotIn('"onmouseover', out)
        self.assertIn("&quot;onmouseover", out)
        self.assertEqual(out.count("<a "), 1)

    def test_bare_urls_link_and_keep_trailing_punctuation_outside(self):
        out = md.to_minihtml("see https://example.com/docs. Thanks")
        self.assertEqual(out, '<p>see <a href="https://example.com/docs">'
                              'https://example.com/docs</a>. Thanks</p>')

    def test_url_inside_code_is_not_linked(self):
        self.assertEqual(md.to_minihtml("`https://x.y`"), "<p><code>https://x.y</code></p>")

    def test_paragraphs_and_line_breaks(self):
        self.assertEqual(md.to_minihtml("one\ntwo\n\nthree"),
                         "<p>one<br>two</p><p>three</p>")

    def test_horizontal_rule_and_quote(self):
        self.assertEqual(md.to_minihtml("---"), '<div class="hr"></div>')
        self.assertEqual(md.to_minihtml("> a\n> b"), "<blockquote><p>a<br>b</p></blockquote>")

    def test_nul_characters_are_dropped(self):
        self.assertEqual(md.to_minihtml("a\x00b"), "<p>ab</p>")

    def test_empty_input(self):
        self.assertEqual(md.to_minihtml(""), "")
        self.assertEqual(md.to_minihtml(None), "")


if __name__ == "__main__":
    unittest.main()
