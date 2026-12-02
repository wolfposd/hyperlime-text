import argparse
import json
import os
import sys
import tempfile

from . import report, runner


def main(argv=None):
    ap = argparse.ArgumentParser(prog="python -m compat", description="Run the package compatibility suite (see the compat package docstring).")
    ap.add_argument("--out", default=os.path.join(tempfile.gettempdir(), "hl-compat-report"),
                    help="output directory (default: $TMPDIR/hl-compat-report)")
    ap.add_argument("--cache", default=None, help="download cache directory (default: system temp)")
    ap.add_argument("--only", action="append", default=[], help="run only this package (repeatable)")
    ap.add_argument("--manifest", default=runner.MANIFEST)
    ap.add_argument("--keep", action="store_true", help="keep the unpacked work directory")
    args = ap.parse_args(argv)
    try:
        sys.stdout.reconfigure(encoding="utf-8")
    except (AttributeError, ValueError):
        pass
    manifest = runner.load_manifest(args.manifest)
    rep = runner.run_suite(manifest, args.out, cache_dir=args.cache,
                           only=[o.lower() for o in args.only], keep=args.keep)
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "report.json"), "w", encoding="utf-8") as fh:
        json.dump(rep, fh, indent=2)
        fh.write("\n")
    md = report.markdown(rep)
    with open(os.path.join(args.out, "report.md"), "w", encoding="utf-8") as fh:
        fh.write(md)
    print()
    print(md)
    print("report written to %s" % args.out)
    return 0  # report only: a failing package never fails the command


if __name__ == "__main__":
    sys.exit(main())
