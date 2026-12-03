# Spell check providers

Hyperlime does not ship a spell checker or dictionaries. Spell checking
comes from a **provider**: an addon you download and install separately (a
program for your platform, written in any language), which Hyperlime runs
as a child process. This keeps the editor small and licence-neutral, and a
provider crash cannot take the editor down.

## Enabling a provider

Install the provider, then in your User Preferences:

```json
{
    "spell_check_provider": ["hl-spell", "--stdio"],
    "dictionary": "Packages/Dictionaries/en_US.dic"
}
```

`spell_check_provider` is the command line: a string, or the program and
its arguments. `dictionary` (a string or a list) is handed to the provider;
a value starting with `Packages/` becomes a path inside the packages
folder, anything else is passed through (a path, or a language name if the
provider understands that). Then turn spell checking on for a view with
**F6** (`toggle_setting {"setting": "spell_check"}`), or set
`"spell_check": true`.

Related settings: `added_words` (counted as correct; **Add to dictionary**
appends here), `ignored_words` (per view; **Ignore**), `spelling_selector`
(which scopes are checked; by default prose in markup, strings and
comments). Commands: `next_misspelling` (Ctrl+F6), `prev_misspelling`
(Ctrl+Shift+F6), `spell_suggestions` (context menu, palette).

## Protocol

The provider reads requests on **stdin** and writes responses on
**stdout**, one JSON object per line (UTF-8, `\n`-terminated). Anything it
writes to **stderr** goes to Hyperlime's log (`HL_LOG=1`). The message
shape is the one the plugin host uses:

- request: `{"id": 1, "method": "check", "params": {...}}`
- response: `{"id": 1, "result": {...}}` or `{"id": 1, "error": "message"}`
- notification (no answer): `{"method": "add_word", "params": {...}}`

Requests are sent one at a time; each should be answered within 5 seconds.
The provider exits when its stdin closes.

| Method | Params | Result |
|---|---|---|
| `initialize` (first) | `dictionaries`: `[string]` (resolved `dictionary` setting), `added_words`: `[string]` | `{"name": string, "languages"?: [string]}`; `name` is shown to the user |
| `check` | `words`: `[string]`, up to 500 per request | `{"misspelled": [string]}`: the words of `words` that are not correct (case as given) |
| `suggest` | `word`: string, `max`: int | `{"suggestions": [string]}`, best first, at most `max` |
| `add_word` (notification) | `word`: string | none; the provider should accept the word from now on (persisting it is optional: Hyperlime also keeps it in `added_words` and sends those with `initialize`) |

Hyperlime decides which words to send: runs of letters with inner
apostrophes (`don't`), at least two letters, not containing digits or
underscores, not camelCase and not all capitals, inside scopes matching
`spelling_selector`, minus `added_words` and `ignored_words`. Each word is
asked about once per window and the answer cached.

## A minimal provider

```python
import json, sys

words = set()
for line in sys.stdin:
    msg = json.loads(line)
    method, params, mid = msg.get("method"), msg.get("params") or {}, msg.get("id")
    if method == "initialize":
        for path in params.get("dictionaries", []):
            with open(path, encoding="utf-8") as f:
                words.update(w.strip().split("/")[0].lower() for w in f)
        words.update(w.lower() for w in params.get("added_words", []))
        result = {"name": "Example speller"}
    elif method == "check":
        result = {"misspelled": [w for w in params["words"] if w.lower() not in words]}
    elif method == "suggest":
        result = {"suggestions": []}
    elif method == "add_word":
        words.add(params["word"].lower())
        continue
    else:
        result = None
    if mid is not None:
        print(json.dumps({"id": mid, "result": result}), flush=True)
```
