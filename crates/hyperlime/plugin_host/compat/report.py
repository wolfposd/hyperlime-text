"""Markdown rendering of the suite's JSON report."""


def _cell(text):
    return str(text).replace("|", "\\|").replace("\n", " ")


def _short(text, n=90):
    text = " ".join(str(text).split())
    return text if len(text) <= n else text[:n - 1] + "…"


def markdown(report):
    pk = report["packages"]
    lines = ["# Package compatibility suite", ""]
    lines.append("**Pass rate: %d / %d (%s%%)**" % (report["passed"], report["total"],
                                                   report["pass_rate"]))
    lines.append("")
    lines.append("Generated %s with Python %s as the driver; each package runs in its own "
                 "interpreter against the fake editor." % (report["generated"],
                                                           report["host_python"]))
    lines += ["", "| Package | Version | Loaded | Commands | Listeners | Smoke | Errors | "
              "Real-editor API gaps | Missing `sublime` names | Result |",
              "|---|---|---|---|---|---|---|---|---|---|"]
    for r in pk:
        loaded = "yes" if r.get("loaded") is not None and not r.get("load_errors") \
            and not r.get("fatal") else "no"
        smoke = r.get("smoke", [])
        smoke_txt = "%d/%d" % (sum(1 for s in smoke if s["ok"]), len(smoke)) if smoke else "-"
        listeners = "%s+%s" % (r.get("n_event_listeners", "-"), r.get("n_view_listeners", "-")) \
            if "n_event_listeners" in r else "-"
        gaps = r.get("real_api_gaps")
        gaps_txt = "unknown" if gaps is None else (", ".join("`%s`" % g for g in gaps) or "none")
        errors = len(r.get("problems", []))
        names = r.get("missing_api_names") or []
        names_txt = ", ".join("`%s`" % n for n in names) or "none"
        lines.append("| %s | %s | %s | %s | %s | %s | %s | %s | %s | %s |" % (
            _cell(r["name"]), _cell(r.get("version", "")), loaded, r.get("n_commands", "-"),
            listeners, smoke_txt, errors, _cell(gaps_txt), _cell(names_txt),
            "**PASS**" if r["passed"] else "**FAIL**"))
    lines += ["", "Listeners are `EventListener` + `ViewEventListener` classes. "
              "\"Real-editor API gaps\" are the host -> editor methods the package called "
              "that `crates/hyperlime/src/plugins/api.rs` does not serve. \"Missing `sublime` names\" "
              "are `sublime.X` / `sublime_plugin.X` names the package's sources use that the "
              "host modules do not define (found statically).", ""]

    # Aggregated gaps.
    counts = {}
    for r in pk:
        for g in r.get("real_api_gaps") or []:
            counts.setdefault(g, []).append(r["name"])
    if counts:
        lines += ["## Top real-editor API gaps", "", "| Method | Hit by |", "|---|---|"]
        for g, who in sorted(counts.items(), key=lambda kv: (-len(kv[1]), kv[0])):
            lines.append("| `%s` | %s |" % (g, ", ".join(who)))
        lines.append("")

    names_hit = {}
    for r in pk:
        for g in r.get("missing_api_names") or []:
            names_hit.setdefault(g, []).append(r["name"])
    if names_hit:
        lines += ["## Missing `sublime` names", "", "| Name | Used by |", "|---|---|"]
        for g, who in sorted(names_hit.items()):
            lines.append("| `%s` | %s |" % (g, ", ".join(who)))
        lines.append("")

    fakes = {}
    for r in pk:
        for g in r.get("fake_api_gaps") or []:
            fakes.setdefault(g, []).append(r["name"])
    if fakes:
        lines += ["## Served by the real editor, not by the fake editor", "",
                  "These only limit what the harness can exercise.", "",
                  ", ".join("`%s`" % g for g in sorted(fakes)), ""]

    lines += ["## Details", ""]
    for r in pk:
        lines.append("### %s %s — %s" % (r["name"], r.get("version", ""),
                                         "pass" if r["passed"] else "fail"))
        notes = []
        if r.get("python_note"):
            notes.append(r["python_note"])
        if r.get("libraries"):
            notes.append("libraries: " + ", ".join(r["libraries"]))
        if r.get("license_detected"):
            notes.append("licence %s (declared %s)" % (r["license_detected"],
                                                       r.get("license_declared")))
        if notes:
            lines.append("_" + "; ".join(notes) + "_")
            lines.append("")
        for p in r.get("problems", [])[:8]:
            lines.append("- " + _short(p, 220))
        if r.get("thread_errors"):
            lines.append("- background thread errors: %d (first: %s)" % (
                len(r["thread_errors"]), _short(r["thread_errors"][0].splitlines()[-1], 160)))
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"
