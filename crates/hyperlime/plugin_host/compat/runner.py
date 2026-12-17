"""Orchestrates the suite: fetch, lay out, run each package in a child
interpreter, derive the API gaps and pass/fail."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

from . import fetch, served_api

HERE = os.path.dirname(os.path.abspath(__file__))
PLUGIN_HOST = os.path.dirname(HERE)
MANIFEST = os.path.join(HERE, "manifest.json")
TIMEOUT = 240


def load_manifest(path=MANIFEST):
    with open(path, encoding="utf-8") as fh:
        return json.load(fh)


def find_python(wanted):
    """``(executable, note)``: an interpreter of version ``wanted`` ("3.8"),
    else the nearest newer one on PATH, else the current one."""
    cur = "%d.%d" % sys.version_info[:2]
    if cur == wanted:
        return sys.executable, None
    exe = shutil.which("python" + wanted)
    if exe:
        return exe, None
    major, minor = (int(x) for x in wanted.split("."))
    for m in range(minor + 1, minor + 12):
        exe = shutil.which("python%d.%d" % (major, m))
        if exe:
            return exe, "wanted Python %s, ran on %d.%d" % (wanted, major, m)
    return sys.executable, "wanted Python %s, ran on %s" % (wanted, cur)


def detect_license(texts):
    """Rough licence id from the LICENSE files of an archive."""
    for text in texts.values():
        low = text.lower()
        if "permission is hereby granted, free of charge" in low:
            return "MIT"
        if "apache license" in low:
            return "Apache-2.0"
        if "gnu lesser general public" in low:
            return "LGPL"
        if "redistribution and use in source and binary forms" in low:
            return "BSD"
    return "unknown"


def prepare(entry, libs_by_name, cache_dir, data_dir):
    """Download and lay out one package; returns metadata for the report.
    Raises FetchError."""
    meta = {}
    os.makedirs(fetch.library_dir(data_dir), exist_ok=True)
    pkg_entry = dict(entry)
    zpath = fetch.download(pkg_entry, cache_dir)
    texts = fetch.read_member(zpath, ("LICENSE", "LICENSE.md", "LICENSE.txt",
                                      "LICENSE.rst", "COPYING")) \
        if entry.get("install") != "sublime-package" else _license_in_package(zpath)
    meta["license_declared"] = entry.get("license")
    meta["license_detected"] = detect_license(texts)
    fetch.install_package(pkg_entry, zpath, data_dir)
    libs = []
    for lib in entry.get("libraries", []):
        le = libs_by_name.get(lib)
        if le is None:
            raise fetch.FetchError("library %r is not in the manifest" % lib)
        lpath = fetch.download(le, cache_dir)
        fetch.install_library(le, lpath, fetch.library_dir(data_dir))
        libs.append("%s %s" % (lib, le.get("version", "")))
    for lib in entry.get("bundled_libraries", []):
        # Libraries the package's own release build vendors into its root.
        le = libs_by_name[lib]
        fetch.install_library(le, fetch.download(le, cache_dir),
                              os.path.join(data_dir, "Packages", entry["name"]))
        libs.append("%s %s (bundled)" % (lib, le.get("version", "")))
    meta["libraries"] = libs
    return meta


def _license_in_package(zpath):
    import zipfile
    out = {}
    with zipfile.ZipFile(zpath) as z:
        for n in z.namelist():
            if n.split("/")[-1] in ("LICENSE", "LICENSE.md", "LICENSE.txt") and "/" not in n:
                out[n] = z.read(n).decode("utf-8", "replace")
    return out


def run_child(spec, python, work):
    spec_path = os.path.join(work, "spec.json")
    out_path = os.path.join(work, "result.json")
    with open(spec_path, "w") as fh:
        json.dump(spec, fh)
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["HOME"] = work  # packages must not touch the real home directory
    try:
        proc = subprocess.run(
            [python, "-m", "compat.child", spec_path, out_path], cwd=PLUGIN_HOST, env=env,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=TIMEOUT)
    except subprocess.TimeoutExpired:
        return {"fatal": "timed out after %ds" % TIMEOUT}
    if not os.path.isfile(out_path):
        tail = proc.stdout.decode("utf-8", "replace")[-1500:]
        return {"fatal": "child exited with %s without a result" % proc.returncode,
                "fatal_traceback": tail}
    with open(out_path) as fh:
        return json.load(fh)


def evaluate(result, served):
    """Derive ``problems``, ``real_gaps``, ``fake_gaps`` and ``passed``."""
    problems = []
    if result.get("fatal"):
        problems.append("fatal: " + result["fatal"])
    problems.extend(result.get("load_errors", []))
    for s in result.get("smoke", []):
        if not s["ok"]:
            problems.append("smoke %s: %s" % (s["action"], (s["error"] or "").splitlines()[-1]))
    called = list(result.get("api_calls", {}))
    gaps = served_api.real_gaps(called, served)
    result["real_api_gaps"] = gaps
    if gaps is None:
        result["fake_api_gaps"] = None
    else:
        result["fake_api_gaps"] = sorted(
            m for m in result.get("unserved_in_fake", []) if m not in gaps)
    result["problems"] = problems
    result["passed"] = not problems
    return result


def run_suite(manifest, out_dir, cache_dir=None, only=None, keep=False, log=print):
    """Run the suite; returns the report dict."""
    cache_dir = cache_dir or os.path.join(tempfile.gettempdir(), "hl-compat-cache")
    served = served_api.served_methods()
    libs_by_name = dict((l["name"], l) for l in manifest.get("libraries", []))
    results = []
    root = tempfile.mkdtemp(prefix="hl-compat-")
    try:
        for entry in manifest["packages"]:
            name = entry["name"]
            if only and name.lower() not in only:
                continue
            log("== %s %s" % (name, entry.get("version", "")))
            data_dir = os.path.join(root, name.replace(" ", "_"))
            os.makedirs(data_dir)
            result = {"name": name, "version": entry.get("version"), "repo": entry.get("repo"),
                      "commit": entry.get("commit")}
            t0 = time.time()
            try:
                result.update(prepare(entry, libs_by_name, cache_dir, data_dir))
            except fetch.FetchError as exc:
                result.update({"fatal": "fetch failed: %s" % exc, "smoke": []})
            else:
                python, note = find_python(entry.get("python", manifest.get("python", "3.8")))
                spec = {"name": name, "data_dir": data_dir,
                        "smoke_commands": entry.get("smoke_commands", []),
                        "scenarios": entry.get("scenarios", []),
                        "user_settings": entry.get("user_settings", {}),
                        "sublime_version": entry.get("sublime_version", 4200)}
                result.update(run_child(spec, python, data_dir))
                result["python_note"] = note
                result["python_wanted"] = entry.get("python")
            evaluate(result, served)
            result["total_seconds"] = round(time.time() - t0, 1)
            log("   %s (%s)" % ("PASS" if result["passed"] else "FAIL",
                                "; ".join(result["problems"][:1]) or "ok"))
            results.append(result)
    finally:
        if keep:
            log("kept work directory %s" % root)
        else:
            shutil.rmtree(root, ignore_errors=True)
    passed = sum(1 for r in results if r["passed"])
    return {"generated": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "host_python": sys.version.split()[0],
            "served_api": served, "total": len(results), "passed": passed,
            "pass_rate": round(100.0 * passed / len(results), 1) if results else 0.0,
            "packages": results}
