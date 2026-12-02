"""Downloading and unpacking the pinned third-party packages.

Nothing downloaded here is ever written under the repository: archives are
cached in a cache directory (default: the system temp dir) and unpacked into
a per-run data directory laid out the way the host expects::

    <data>/Packages/<Name>/...            loose package
    <data>/Installed Packages/<Name>.sublime-package
    <data>/Lib/python38/<library>/...     Package Control style libraries

All sources are pinned in ``manifest.json`` by commit (GitHub archives) or by
release asset plus SHA-256, so two runs fetch the same bytes.
"""

import hashlib
import os
import shutil
import urllib.request
import zipfile

USER_AGENT = "hyperlime-compat-suite"


class FetchError(Exception):
    pass


def archive_url(entry):
    """The pinned download URL of a manifest entry."""
    if entry.get("wheel_url"):
        return entry["wheel_url"]
    if entry.get("asset_url"):
        return entry["asset_url"]
    return "https://codeload.github.com/%s/zip/%s" % (entry["repo"], entry["commit"])


def download(entry, cache_dir):
    """Download the entry's archive into ``cache_dir`` (cached); returns the path."""
    os.makedirs(cache_dir, exist_ok=True)
    url = archive_url(entry)
    key = hashlib.sha1(url.encode("utf-8")).hexdigest()[:12]
    dest = os.path.join(cache_dir, "%s-%s.zip" % (entry["name"].replace(" ", "_"), key))
    if os.path.isfile(dest) and zipfile.is_zipfile(dest):
        _verify(entry, dest)
        return dest
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    tmp = dest + ".part"
    try:
        with urllib.request.urlopen(req, timeout=120) as r, open(tmp, "wb") as fh:
            shutil.copyfileobj(r, fh)
    except Exception as exc:
        raise FetchError("download of %s failed: %s" % (url, exc))
    if not zipfile.is_zipfile(tmp):
        os.remove(tmp)
        raise FetchError("%s is not a zip archive" % url)
    os.replace(tmp, dest)
    _verify(entry, dest)
    return dest


def _verify(entry, path):
    want = entry.get("sha256")
    if not want:
        return
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 16), b""):
            h.update(chunk)
    if h.hexdigest() != want:
        os.remove(path)
        raise FetchError("sha256 mismatch for %s: got %s, pinned %s"
                         % (entry["name"], h.hexdigest(), want))


def _extract_stripped(zip_path, dest, subdir=""):
    """Unpack a GitHub archive (single top-level dir) into ``dest``, dropping
    that directory and keeping only ``subdir`` of it. Refuses path escapes."""
    os.makedirs(dest, exist_ok=True)
    dest_real = os.path.realpath(dest)
    with zipfile.ZipFile(zip_path) as z:
        names = z.namelist()
        top = names[0].split("/", 1)[0] + "/"
        prefix = top + (subdir.strip("/") + "/" if subdir else "")
        for info in z.infolist():
            if not info.filename.startswith(prefix) or info.filename.endswith("/"):
                continue
            rel = info.filename[len(prefix):]
            target = os.path.realpath(os.path.join(dest, *rel.split("/")))
            if not target.startswith(dest_real + os.sep):
                raise FetchError("unsafe path in archive: %s" % info.filename)
            os.makedirs(os.path.dirname(target), exist_ok=True)
            with z.open(info) as src, open(target, "wb") as out:
                shutil.copyfileobj(src, out)


def read_member(zip_path, suffixes):
    """Return ``{basename: text}`` of archive members whose basename matches
    one of ``suffixes`` (top-level only), e.g. the licence file."""
    out = {}
    with zipfile.ZipFile(zip_path) as z:
        for n in z.namelist():
            parts = n.split("/")
            if len(parts) == 2 and parts[1] in suffixes:
                out[parts[1]] = z.read(n).decode("utf-8", "replace")
    return out


def install_package(entry, zip_path, data_dir):
    """Lay a package out under ``data_dir``; returns the Packages-relative name."""
    name = entry["name"]
    if entry.get("install") == "sublime-package":
        installed = os.path.join(data_dir, "Installed Packages")
        os.makedirs(installed, exist_ok=True)
        shutil.copyfile(zip_path, os.path.join(installed, name + ".sublime-package"))
        return name
    _extract_stripped(zip_path, os.path.join(data_dir, "Packages", name),
                      entry.get("subdir", ""))
    return name


def library_dir(data_dir):
    return os.path.join(data_dir, "Lib", "python38")


def install_library(entry, zip_path, lib):
    """Unpack a library into ``lib`` (``Lib/python38``, like Package Control, or
    a package directory for libraries the package's release build bundles).

    A ``wheel`` is unpacked as is (minus ``*.dist-info``); an ``archive`` (a
    GitHub archive) contributes its ``module`` directory.
    """
    os.makedirs(lib, exist_ok=True)
    lib_real = os.path.realpath(lib)
    wheel = entry.get("kind") == "wheel"
    with zipfile.ZipFile(zip_path) as z:
        top = "" if wheel else z.namelist()[0].split("/", 1)[0] + "/"
        module = entry.get("module", entry["name"])
        for info in z.infolist():
            fn = info.filename
            if fn.endswith("/") or not fn.startswith(top):
                continue
            rel = fn[len(top):]
            if wheel:
                if rel.split("/", 1)[0].endswith((".dist-info", ".data")):
                    continue
            elif not (rel == module + ".py" or rel.startswith(module + "/")):
                continue
            target = os.path.realpath(os.path.join(lib, *rel.split("/")))
            if not target.startswith(lib_real + os.sep):
                raise FetchError("unsafe path in archive: %s" % fn)
            os.makedirs(os.path.dirname(target), exist_ok=True)
            with z.open(info) as src, open(target, "wb") as out:
                shutil.copyfileobj(src, out)
