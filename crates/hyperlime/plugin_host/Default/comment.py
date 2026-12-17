"""Hyperlime's built-in ``Default.comment``: what packages import to find out
how to comment code. Written from how packages use it, not from Sublime's
file; a loose ``Packages/Default/comment.py`` overrides it.

``toggle_comment`` itself is a native command; this module only provides the
lookup of the comment markers that the syntax's preferences define
(``TM_COMMENT_START`` / ``TM_COMMENT_END`` / ``TM_COMMENT_DISABLE_INDENT``,
optionally numbered ``_2``, ``_3``, ...).
"""


def build_comment_data(view, pt):
    """The comment styles at point ``pt`` of ``view`` as
    ``(line_comments, block_comments)``:

    * ``line_comments``: ``[(start, disable_indent), ...]``
    * ``block_comments``: ``[(start, end, disable_indent), ...]``

    ``disable_indent`` is true when the marker goes to column 0 instead of the
    indentation. Both lists are empty where the syntax has no comments.
    """
    shell_vars = view.meta_info("shellVariables", pt)
    if not shell_vars:
        return ([], [])

    all_vars = {}
    for v in shell_vars:
        if "name" in v and "value" in v:
            all_vars[v["name"]] = v["value"]

    line_comments = []
    block_comments = []
    suffix = ""
    n = 1
    while True:
        start = all_vars.get("TM_COMMENT_START" + suffix)
        end = all_vars.get("TM_COMMENT_END" + suffix)
        disable_indent = all_vars.get("TM_COMMENT_DISABLE_INDENT" + suffix) == "yes"
        if start and end:
            block_comments.append((start, end, disable_indent))
        elif start:
            line_comments.append((start, disable_indent))
        elif not start and not end:
            # The numbering has ended (a gap ends it, as in Sublime).
            break
        n += 1
        suffix = "_%d" % n
    return (line_comments, block_comments)
