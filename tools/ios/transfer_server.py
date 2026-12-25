#!/usr/bin/env python3
r"""The PC end of the phone's network link: serves data to the app and receives its logs.

    python tools/ios/transfer_server.py --new-key                       (once: writes the key file)
    python tools/ios/transfer_server.py ^
        --map library-cache=D:\bmvi\metal-cache ^
        --map bootpack=D:\bmvi\bootpack ^
        --file baremetal.env=D:\bmvi\baremetal.env

The phone and this PC are in one private Tailscale network. The server listens on this PC's
tailnet address only (never the LAN or all interfaces), every request must carry the token derived
from the key, and every body, in both directions, is encrypted and authenticated with
ChaCha20-Poly1305 under a key derived from the same key file. The app has the key baked in at build
time (tools/ios/build_ipa.py reads the same file). The key file lives outside the repository.

What the app sees is one tree, the layout of its Documents folder: `--map NAME=DIR` puts a folder
there under NAME (the same NAME twice merges), `--file NAME=PATH` one file. The app fetches the
manifest (path, size, SHA-256 of every file), downloads what it lacks in 4 MiB pieces (a broken
download resumes), and checks each file's hash. Uploads go to
<uploads>\<build>\<run>\<name>, appended at the offset the app names.

Protocol (version 1), all over HTTP/1.1:
  header  X-BM-Auth: first 32 hex digits of SHA-256("baremetal-transfer-auth-v1" + key)
  body    12-byte nonce, then ChaCha20-Poly1305(key = SHA-256("baremetal-transfer-enc-v1" + key),
          associated data = "req:" or "resp:" + the request's path and query)
  GET  /v1/hello                           -> "ok <unix time> <manifest id>"
  GET  /v1/manifest                        -> "# manifest v1 <id>", then "<sha256> <size> <path>" lines
       (?since=<id>: if the list's id is still <id>, only "# unchanged <id>"; the phone keeps the list it has)
       (&parts=1: only "# parts <id> <bytes>"; the phone then fetches the list in pieces, several at once:)
  GET  /v1/manifest-part?m=<id>&o=<offset>&n=<length>   -> those bytes of the list (409 if it changed)
  GET  /v1/named?name=<name>               -> the bytes of a --file entry (the settings files), for a Boot
       without a Sync; 404 for any other name
  GET  /v1/file?i=<line>&o=<offset>&n=<length>&m=<manifest id>   -> the bytes (409 if the manifest changed)
  GET  /v1/pack?i=<line>,<line>,...&m=<manifest id>   -> several small files in one answer: for each, a
                                             4-byte little-endian length, then its bytes (at most 8 MiB in all)
  POST /v1/upload?build=<id>&run=<id>&name=<path>&o=<offset>     -> "ok <size now>"
       (&gap=1: the bytes may land past the file's end, which is then filled with zeros, and nothing
       after them is cut off; the phone sends a large file's pieces so, several at once)
       (<name>.sha256, "sha256 <hex>  size <bytes>": checked against <name> here first; if they
       differ, <name> is set aside as <name>.bad-<time> and the answer is 409, so the app sends the
       file again from 0)
  GET  /v1/range?a=<archive>&o=<offset>&n=<length>   -> those bytes of one of the title's ORIGINAL
                                             files (only with --originals DIR; see below)
  GET  /v1/hello?quiet=1                   -> as hello, without a line here (keeps a connection warm)
  POST /v1/convert?key=<64 hex>            -> a shader library the phone lacks, converted here (only with
                                             --convert-cache; see below)
  GET  /v1/converted?key=<64 hex>&o=<offset>&n=<length>   -> more bytes of that library

`--originals DIR` names the folder of the title's original files. The packs on the phone are sparse:
they hold what recorded runs read. When the title reads something else, the app asks for exactly
those bytes with /v1/range (`a` is the file's path under DIR with forward slashes, e.g. levels.rpf
or pack/story000/story000.rpf) and keeps the answer beside the pack. The request is read-only and
confined to DIR: a name with "..", a drive, a backslash or an absolute path is refused, and so is
anything that resolves outside DIR. Every request is written to <uploads>\miss-requests.log
(time, phone, archive, offset, length, outcome), so the PC has the list of what the pack lacks even
if the phone dies. Without the option the request answers 404.

`--convert-cache DIR --prebake EXE --converter DLL`: shader libraries converted on request. The title on
the phone meets a shader whose Metal library is not in its cache; the app sends the miss (/v1/convert,
body: 4-byte little-endian length, the miss record's text of that length, then the DXIL). If DIR\<key>
exists it is the answer. Otherwise the server writes DIR\missing\<key>.txt and <key>.dxil, runs
`EXE --misses DIR --only <key> --converter DLL` (no shell; nothing of the request but the checked key is
on the command line; up to 4 runs side by side, each of a different key, a key converted once) and answers with DIR\<key>. The answer's first byte says which:
0, then the file's size (8 bytes, little-endian) and its first 64 KiB at most (the app fetches the rest
with /v1/converted, several pieces at once); 1, then the reason, when EXE says it cannot convert this
one (exit code 3: the last line it wrote). Anything else (another exit code, no output file, 60 s
without an end) is status 500: a fault here, and the app may ask again. Each request is a line of
<uploads>\convert-requests.log. DIR is usually also mapped as library-cache, so a later sync carries what
was converted; `--exclude-dir missing` keeps the misses themselves out of what is served.

`--archives NAME=DIR`: the Metal pipeline archives the phone's runs write (Documents/<NAME>/
pipelines-<gpu>-<secs>-<pid>-<seq>[-<write>].metalarchive, each written once) outlive an install, whose
container starts empty. The app uploads each as it would a large log; once its hash checks out here, it
is linked (or copied) into DIR, and each GPU's files there are cut to the caps the phone's loader keeps
(archive.rs: 64 small files, 2 GiB, a run's files together), by the dates in their names, so a file the
phone would drop is not sent back forever. DIR is served as NAME (beside the shader libraries), so a
sync brings them back; the app never replaces an archive it has. DIR stays on this PC.

Needs the `cryptography` package (pip install cryptography).
"""
import argparse
import fnmatch
import hashlib
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

WORK = Path(os.environ.get("BAREMETAL_IOS_WORK", Path.home() / "BareMetalVI-iOS-work"))  # as in ios_env.py
DEFAULT_KEY = WORK / "key.txt"
DEFAULT_UPLOADS = WORK / "device-logs"
DEFAULT_PORT = 8765
CHUNK_MAX = 8 << 20
SAFE_ID = re.compile(r"^[A-Za-z0-9._-]{1,64}$")
SHADER_KEY = re.compile(r"^[0-9a-f]{64}$")
CONVERT_HEAD = 64 << 10
TAILSCALE = r"C:\Program Files\Tailscale\tailscale.exe"
# A Metal pipeline archive a run on the phone wrote: pipelines-<gpu>-<secs>-<pid>-<seq>[-<write>]
# (crates/baremetal-metal/src/archive.rs), and the caps the phone's loader keeps them under.
ARCHIVE_FILE = re.compile(r"^(pipelines-[0-9a-f]{8})-(\d{1,20})-(\d{1,20})-(\d{1,20})(?:-(\d{1,20}))?\.metalarchive$")
ARCHIVE_MAX_FILES = 64
ARCHIVE_MAX_BYTES = 2 << 30
ARCHIVE_BIG = 256 << 20


def archive_drops(files):
    """The names of `files` ((name, size) of one GPU's archives) that the phone's loader would not
    keep: archive.rs's keep_files, with the names' (secs, seq, write) for its dates. A run's files
    go together, as new as its newest; big runs (a file of ARCHIVE_BIG or more) take the bytes
    first, newest first; then small runs, newest first, while bytes are left, until one more would
    make the small runs' files more than ARCHIVE_MAX_FILES (the newest is kept whatever its number)."""
    def key(name):
        m = ARCHIVE_FILE.match(name)
        return int(m[2]), int(m[4]), int(m[5] or 0), name
    runs = {}
    for name, size in sorted(files, key=lambda f: key(f[0]), reverse=True):
        m = ARCHIVE_FILE.match(name)
        run = runs.setdefault(f"{m[1]}-{m[2]}-{m[3]}-{m[4]}", [[], 0, False])
        run[0].append(name)
        run[1] += size
        run[2] |= size >= ARCHIVE_BIG
    dropped, total = set(), 0
    for names, size, big in runs.values():
        if big:
            if total + size <= ARCHIVE_MAX_BYTES:
                total += size
            else:
                dropped.update(names)
    small, full = 0, False
    for names, size, big in runs.values():
        if big:
            continue
        full |= small > 0 and small + len(names) > ARCHIVE_MAX_FILES
        if not full and total + size <= ARCHIVE_MAX_BYTES:
            total += size
            small += len(names)
        else:
            dropped.update(names)
    return dropped


class Archives:
    """The phone's pipeline archives kept here across its installs (see --archives)."""

    def __init__(self, name: str, folder: Path):
        self.name, self.folder, self.lock = name, folder, threading.Lock()

    def take(self, upload: Path, file: str):
        """A verified upload of the archive `file`: linked into the folder, then the caps."""
        target = self.folder / file
        with self.lock:
            if not (target.is_file() and target.stat().st_size == upload.stat().st_size):
                part = target.with_name(target.name + ".part")
                part.unlink(missing_ok=True)
                try:
                    os.link(upload, part)
                except OSError:
                    shutil.copyfile(upload, part)
                os.replace(part, target)
            dropped = self.prune(ARCHIVE_FILE.match(file)[1])
        kept = "dropped at once by the caps" if file in dropped else "kept"
        print(f"{time.strftime('%H:%M:%S')} pipeline archive {file} ({upload.stat().st_size >> 20} MB): {kept}"
              + (f"; {len(dropped)} older dropped" if dropped and file not in dropped else ""))

    def prune(self, prefix=None):
        """Deletes the files of each GPU (or of `prefix`) past the caps; returns their names."""
        groups = {}
        for e in os.scandir(self.folder):
            m = ARCHIVE_FILE.match(e.name)
            if e.is_file() and m and prefix in (None, m[1]):
                groups.setdefault(m[1], []).append((e.name, e.stat().st_size))
        dropped = set()
        for files in groups.values():
            dropped |= archive_drops(files)
        for name in dropped:
            (self.folder / name).unlink(missing_ok=True)
        return dropped


def read_key(path: Path) -> bytes:
    text = path.read_text().strip()
    key = bytes.fromhex(text)
    if len(key) != 32:
        sys.exit(f"{path}: expected 64 hex digits")
    return key


def derive(key: bytes):
    token = hashlib.sha256(b"baremetal-transfer-auth-v1" + key).hexdigest()[:32]
    enc = hashlib.sha256(b"baremetal-transfer-enc-v1" + key).digest()
    return token, enc


def tailnet_address() -> str:
    exe = TAILSCALE if os.path.exists(TAILSCALE) else "tailscale"
    try:
        out = subprocess.run([exe, "ip", "-4"], capture_output=True, text=True, timeout=10).stdout.split()
    except (OSError, subprocess.TimeoutExpired):
        out = []
    if not out:
        sys.exit("no tailnet address: is Tailscale running and signed in? (or pass --bind ADDRESS)")
    return out[0]


def safe_relative(name: str) -> bool:
    parts = name.split("/")
    return bool(name) and not name.startswith("/") and "\\" not in name and ":" not in name \
        and all(p not in ("", ".", "..") for p in parts) and len(name) < 512


class Tree:
    """The files on offer, with their hashes (cached by size and modification time)."""

    def __init__(self, maps, files, cache: Path, exclude=(), exclude_dirs=()):
        self.maps, self.files, self.cache_path, self.exclude = maps, files, cache, tuple(exclude)
        self.exclude_dirs = frozenset(exclude_dirs)
        self.lock = threading.Lock()
        try:
            self.cache = json.loads(cache.read_text())
        except (OSError, ValueError):
            self.cache = {}
        self.entries, self.text, self.id = [], "", ""
        self.refresh()

    def scan(self, root: Path):
        """The files under `root` on offer: (path below root with '/', path, size, modification time).

        One directory listing per folder, whose entries carry the size and time (on Windows without
        a call per file): a rescan of some 60,000 files took 7 s with a stat per file."""
        out = []
        stack = [(str(root), ())]
        while stack:
            folder, parts = stack.pop()
            try:
                listing = os.scandir(folder)
            except OSError:
                continue
            with listing:
                for e in listing:
                    if e.is_dir():
                        # An excluded folder's files are not served at any depth.
                        if e.name not in self.exclude_dirs:
                            stack.append((e.path, parts + (e.name,)))
                    # Unfinished files and build logs stay here. A pack marker (<pack>.gpk.done) is
                    # served: the packed-data reader takes a pack only when its marker is beside it.
                    elif e.is_file() and not e.name.endswith((".part", ".log")) \
                            and not any(fnmatch.fnmatch(e.name, pattern) for pattern in self.exclude):
                        st = e.stat()
                        out.append(("/".join(parts + (e.name,)), Path(e.path), st.st_size, st.st_mtime_ns))
        return out

    def refresh(self):
        found = {}
        for name, root in self.maps:
            for inside, path, size, mtime in self.scan(root):
                found[f"{name}/{inside}"] = (path, size, mtime)
        for name, path in self.files:
            if path.is_file():
                st = path.stat()
                found[name] = (path, st.st_size, st.st_mtime_ns)
        entries = []
        for rel in sorted(found):
            path, size, mtime = found[rel]
            if not safe_relative(rel):
                print(f"  skipped (name not allowed): {rel}")
                continue
            key = f"{path}|{size}|{mtime}"
            digest = self.cache.get(key)
            if digest is None:
                h = hashlib.sha256()
                with open(path, "rb") as f:
                    for block in iter(lambda: f.read(1 << 20), b""):
                        h.update(block)
                digest = self.cache[key] = h.hexdigest()
            entries.append((digest, size, rel, path))
        body = "".join(f"{d} {s} {r}\n" for d, s, r, _ in entries)
        ident = hashlib.sha256(body.encode()).hexdigest()[:16]
        with self.lock:
            self.entries, self.id = entries, ident
            self.text = f"# manifest v1 {ident}\n{body}"
        try:
            self.cache_path.parent.mkdir(parents=True, exist_ok=True)
            self.cache_path.write_text(json.dumps(self.cache))
        except OSError:
            pass
        return len(entries), sum(e[1] for e in entries)


class Originals:
    """The title's original files, read by range for the app (see --originals)."""

    def __init__(self, root: Path, log: Path):
        self.root, self.log_path, self.lock = root.resolve(), log, threading.Lock()
        self.count = 0

    def locate(self, archive: str):
        """The file `archive` names, or None if the name is not allowed or leads out of the folder."""
        if not safe_relative(archive):
            return None
        try:
            path = (self.root / archive).resolve(strict=True)
        except (OSError, RuntimeError, ValueError):
            return None
        if not path.is_relative_to(self.root) or not path.is_file():
            return None
        return path

    def read(self, archive: str, offset: int, length: int):
        """(status, bytes): 200 with exactly `length` bytes, 404 no such file, 416 past its end."""
        path = self.locate(archive)
        if path is None:
            return 404, b""
        with open(path, "rb") as f:
            size = f.seek(0, 2)
            if offset + length > size:
                return 416, b""
            f.seek(offset)
            data = f.read(length)
        return (200, data) if len(data) == length else (416, b"")

    def note(self, client: str, archive: str, offset, length, outcome: str):
        line = f"{time.strftime('%Y-%m-%d %H:%M:%S')} {client} {archive} {offset} {length} {outcome}\n"
        with self.lock:
            self.count += 1
            count = self.count
            try:
                with open(self.log_path, "a", encoding="utf-8") as f:
                    f.write(line)
            except OSError as e:
                print(f"  cannot write {self.log_path}: {e}")
        # The screen gets the first ones and then every hundredth; the file has every one.
        if count <= 20 or count % 100 == 0 or outcome != "ok":
            print(f"{time.strftime('%H:%M:%S')} range {count}: {archive} at {offset}, {length} bytes: {outcome}")


class Converter:
    """Shader libraries converted for the phone on request (see --convert-cache)."""

    # Conversions run side by side, each of a different key: the phone meets new shaders in bursts
    # (13-16 a minute in boot 1797609684), and one at a time made it wait 164 s for 21.6 s of
    # converting. Each run touches only its own record and writes its library atomically.
    PARALLEL = 4

    def __init__(self, cache: Path, prebake: Path, dll: Path, log: Path):
        self.cache, self.prebake, self.dll, self.log_path = cache.resolve(), prebake, dll, log
        self.log_lock, self.count = threading.Lock(), 0
        self.slots = threading.BoundedSemaphore(self.PARALLEL)
        # One lock per key being converted: a second request for the same key waits for the first
        # and then finds its library, so a key is converted once.
        self.keys_lock, self.keys = threading.Lock(), {}

    def library(self, key: str):
        """The converted library of `key`, or None. `key` is checked by the caller."""
        path = self.cache / key
        return path if path.is_file() else None

    def convert(self, key: str, record: bytes, dxil: bytes):
        """(0, path): the library is there; (1, text): it cannot be converted; (2, text): a fault here."""
        with self.keys_lock:
            entry = self.keys.setdefault(key, [threading.Lock(), 0])
            entry[1] += 1
        try:
            with entry[0]:
                out = self.library(key)
                if out is not None:
                    return 0, out, "already there"
                with self.slots:
                    return self._convert(key, record, dxil)
        finally:
            with self.keys_lock:
                entry[1] -= 1
                if entry[1] == 0:
                    del self.keys[key]

    def _convert(self, key: str, record: bytes, dxil: bytes):
        """`convert` for a key no other request is converting, with a slot held."""
        started = time.monotonic()
        missing = self.cache / "missing"
        try:
            missing.mkdir(exist_ok=True)
            for ext, data in ((".txt", record), (".dxil", dxil)):
                part = missing / f"{key}{ext}.part"
                part.write_bytes(data)
                os.replace(part, missing / f"{key}{ext}")
            done = subprocess.run(
                [str(self.prebake), "--misses", str(self.cache), "--only", key, "--converter", str(self.dll)],
                capture_output=True, text=True, errors="replace", timeout=60, stdin=subprocess.DEVNULL,
                creationflags=getattr(subprocess, "BELOW_NORMAL_PRIORITY_CLASS", 0))
        except (OSError, subprocess.TimeoutExpired) as e:
            return 2, None, f"{type(e).__name__}: {e}"
        # The verdict is the last line the converter prints ("refused: <why>"); its stderr only if
        # it printed nothing.
        said = [line.strip() for line in done.stdout.splitlines() if line.strip()] \
            or [line.strip() for line in done.stderr.splitlines() if line.strip()]
        last = said[-1][:400] if said else ""
        out = self.library(key)
        if done.returncode == 0 and out is not None:
            return 0, out, f"converted in {time.monotonic() - started:.2f} s"
        if done.returncode == 3:
            return 1, None, last or "the converter gave no reason"
        return 2, None, f"exit code {done.returncode}" + (", no output file" if done.returncode == 0 else "") + f": {last}"

    def note(self, client: str, key: str, outcome: str):
        line = f"{time.strftime('%Y-%m-%d %H:%M:%S')} {client} {key} {outcome}\n"
        with self.log_lock:
            self.count += 1
            count = self.count
            try:
                with open(self.log_path, "a", encoding="utf-8") as f:
                    f.write(line)
            except OSError as e:
                print(f"  cannot write {self.log_path}: {e}")
        if count <= 20 or count % 100 == 0 or not outcome.startswith(("converted", "already")):
            print(f"{time.strftime('%H:%M:%S')} convert {count}: {key[:16]}: {outcome}")


def make_handler(tree: Tree, token: str, enc_key: bytes, uploads: Path, originals=None, converter=None,
                 archives=None):
    from cryptography.exceptions import InvalidTag
    from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305
    aead = ChaCha20Poly1305(enc_key)

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"   # connections are kept open between requests
        timeout = 180                   # a connection that went silent is dropped
        server_version = "bm"
        sys_version = ""

        def log_message(self, fmt, *args):
            pass

        def reply(self, status: int, plain: bytes = b""):
            body = b""
            if status == 200:
                nonce = secrets.token_bytes(12)
                body = nonce + aead.encrypt(nonce, plain, b"resp:" + self.path.encode())
            self.send_response(status)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Content-Type", "application/octet-stream")
            if self.close_connection:
                self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)

        def authorised(self) -> bool:
            given = self.headers.get("X-BM-Auth", "")
            if not secrets.compare_digest(given, token):
                self.reply(401)
                print(f"{time.strftime('%H:%M:%S')} refused (no valid token) from {self.client_address[0]}: {self.path[:60]}")
                return False
            return True

        def do_GET(self):
            if not self.authorised():
                return
            url = urlsplit(self.path)
            q = {k: v[0] for k, v in parse_qs(url.query).items()}
            if url.path == "/v1/hello":
                if "quiet" not in q:
                    print(f"{time.strftime('%H:%M:%S')} hello from {self.client_address[0]}")
                return self.reply(200, f"ok {int(time.time())} {tree.id}".encode())
            if url.path == "/v1/manifest":
                count, size = tree.refresh()
                if q.get("since") == tree.id:
                    print(f"{time.strftime('%H:%M:%S')} manifest {tree.id}: unchanged, not sent again")
                    return self.reply(200, f"# unchanged {tree.id}\n".encode())
                if q.get("parts") == "1":
                    with tree.lock:
                        ident, length = tree.id, len(tree.text.encode())
                    print(f"{time.strftime('%H:%M:%S')} manifest {ident}: {count} files, {size >> 20} MB, "
                          f"{length} bytes, sent in parts")
                    return self.reply(200, f"# parts {ident} {length}\n".encode())
                print(f"{time.strftime('%H:%M:%S')} manifest {tree.id}: {count} files, {size >> 20} MB")
                return self.reply(200, tree.text.encode())
            if url.path == "/v1/manifest-part":
                with tree.lock:
                    ident, body = tree.id, tree.text.encode()
                if q.get("m") != ident:
                    return self.reply(409)  # the list changed: the phone asks for it again
                try:
                    o, n = int(q.get("o", "-1")), int(q.get("n", "-1"))
                except ValueError:
                    return self.reply(400)
                if not (0 <= o <= len(body) and 0 < n <= CHUNK_MAX):
                    return self.reply(400)
                return self.reply(200, body[o:o + n])
            if url.path == "/v1/named":
                name = q.get("name", "")
                path = dict(tree.files).get(name)
                if path is None or not path.is_file() or path.stat().st_size > CHUNK_MAX:
                    return self.reply(404)
                print(f"{time.strftime('%H:%M:%S')} named {name} to {self.client_address[0]}")
                return self.reply(200, path.read_bytes())
            if url.path == "/v1/file":
                try:
                    index, offset, length = int(q["i"]), int(q["o"]), int(q["n"])
                except (KeyError, ValueError):
                    return self.reply(400)
                with tree.lock:
                    stale = q.get("m") != tree.id or not 0 <= index < len(tree.entries)
                    entry = None if stale else tree.entries[index]
                if entry is None:
                    return self.reply(409)
                _, size, rel, path = entry
                if not 0 <= offset <= size or not 0 < length <= CHUNK_MAX:
                    return self.reply(400)
                with open(path, "rb") as f:
                    f.seek(offset)
                    data = f.read(min(length, size - offset))
                if offset == 0:
                    print(f"{time.strftime('%H:%M:%S')} sending {rel} ({size >> 10} KB)")
                return self.reply(200, data)
            if url.path == "/v1/pack":
                try:
                    indices = [int(x) for x in q["i"].split(",")]
                except (KeyError, ValueError):
                    return self.reply(400)
                with tree.lock:
                    stale = q.get("m") != tree.id or any(not 0 <= i < len(tree.entries) for i in indices)
                    chosen = [] if stale else [tree.entries[i] for i in indices]
                if stale:
                    return self.reply(409)
                if not chosen or len(chosen) > 256 or sum(e[1] for e in chosen) > CHUNK_MAX:
                    return self.reply(400)
                out = bytearray()
                for _, size, rel, path in chosen:
                    data = path.read_bytes()
                    if len(data) != size:
                        return self.reply(409)  # changed since the manifest was made
                    out += len(data).to_bytes(4, "little") + data
                return self.reply(200, bytes(out))
            if url.path == "/v1/range" and originals is not None:
                archive, client = q.get("a", ""), self.client_address[0]
                try:
                    offset, length = int(q["o"]), int(q["n"])
                except (KeyError, ValueError):
                    offset = length = None
                if offset is None or offset < 0 or not 0 < length <= CHUNK_MAX:
                    originals.note(client, repr(archive[:200]), q.get("o", "?")[:24], q.get("n", "?")[:24], "refused (bad request)")
                    return self.reply(400)
                status, data = originals.read(archive, offset, length)
                outcome = {200: "ok", 404: "refused (no such file in the folder)", 416: "refused (past the end of the file)"}[status]
                originals.note(client, archive if status != 404 else repr(archive[:200]), offset, length, outcome)
                return self.reply(status, data)
            if url.path == "/v1/converted" and converter is not None:
                key = q.get("key", "")
                try:
                    offset, length = int(q["o"]), int(q["n"])
                except (KeyError, ValueError):
                    return self.reply(400)
                path = converter.library(key) if SHADER_KEY.match(key) else None
                if path is None:
                    return self.reply(404)
                if offset < 0 or not 0 < length <= CHUNK_MAX:
                    return self.reply(400)
                with open(path, "rb") as f:
                    f.seek(offset)
                    data = f.read(length)
                return self.reply(200, data) if len(data) == length else self.reply(416)
            self.reply(404)

        def do_POST(self):
            if not self.authorised():
                return
            url = urlsplit(self.path)
            q = {k: v[0] for k, v in parse_qs(url.query).items()}
            try:
                length = int(self.headers.get("Content-Length", "-1"))
            except ValueError:
                length = -1
            convert = url.path == "/v1/convert" and converter is not None
            known = url.path == "/v1/upload" or convert
            if not known or not 12 + 16 <= length <= CHUNK_MAX + 64:
                # The body is not read, so this connection cannot carry another request: what follows
                # the header would be taken for one. Closed after the answer.
                self.close_connection = True
                return self.reply(404 if not known else 413 if length > CHUNK_MAX + 64 else 400)
            body = self.rfile.read(length)
            try:
                plain = aead.decrypt(body[:12], body[12:], b"req:" + self.path.encode())
            except InvalidTag:
                return self.reply(403)
            if convert:
                key, client = q.get("key", ""), self.client_address[0]
                text = int.from_bytes(plain[:4], "little") if len(plain) >= 4 else -1
                if not SHADER_KEY.match(key) or not 0 <= text <= len(plain) - 4 or len(plain) == 4 + text:
                    converter.note(client, repr(key[:80]), "refused (bad request)")
                    return self.reply(400)
                what, path, said = converter.convert(key, plain[4:4 + text], plain[4 + text:])
                if what == 0:
                    with open(path, "rb") as f:
                        size = f.seek(0, 2)
                        f.seek(0)
                        head = f.read(CONVERT_HEAD)
                    converter.note(client, key, f"{said} ({size} bytes)")
                    return self.reply(200, b"\x00" + size.to_bytes(8, "little") + head)
                if what == 1:
                    converter.note(client, key, f"cannot be converted: {said}")
                    return self.reply(200, b"\x01" + said.encode())
                converter.note(client, key, f"FAULT: {said}")
                return self.reply(500)
            build, run, name = q.get("build", ""), q.get("run", ""), q.get("name", "")
            try:
                offset = int(q.get("o", "0"))
            except ValueError:
                return self.reply(400)
            if not SAFE_ID.match(build) or not SAFE_ID.match(run) or not safe_relative(name) or offset < 0:
                return self.reply(400)
            gap = q.get("gap") == "1"
            target = uploads / build / run / name
            target.parent.mkdir(parents=True, exist_ok=True)
            if name.endswith(".sha256") and offset == 0 and not gap:
                said = re.fullmatch(rb"sha256 ([0-9a-f]{64})\s+size (\d+)\s*", plain)
                if said:
                    copy = target.with_name(target.name[: -len(".sha256")])
                    h, size = hashlib.sha256(), -1
                    if copy.is_file():
                        with open(copy, "rb") as f:
                            for block in iter(lambda: f.read(1 << 20), b""):
                                h.update(block)
                        size = copy.stat().st_size
                    if h.hexdigest() != said[1].decode() or size != int(said[2]):
                        if size >= 0:
                            aside = copy.with_name(f"{copy.name}.bad-{time.strftime('%Y%m%d-%H%M%S')}")
                            copy.rename(aside)
                        print(f"{time.strftime('%H:%M:%S')} hash mismatch: {build}/{run}/{name[: -len('.sha256')]} "
                              f"({size} bytes) is not what the phone hashed ({said[2].decode()} bytes); "
                              f"{'set aside, ' if size >= 0 else ''}the phone sends it again")
                        return self.reply(409)
                    print(f"{time.strftime('%H:%M:%S')} verified {build}/{run}/{name[: -len('.sha256')]} ({size} bytes)")
                    folder, _, file = name[: -len(".sha256")].rpartition("/")
                    if archives is not None and folder == archives.name and ARCHIVE_FILE.match(file):
                        try:
                            archives.take(copy, file)
                        except OSError as e:
                            print(f"{time.strftime('%H:%M:%S')} pipeline archive {file}: not kept ({e})")
            # Opened without truncating: pieces of one file may arrive on several connections at once.
            fd = os.open(target, os.O_RDWR | os.O_CREAT | getattr(os, "O_BINARY", 0))
            with os.fdopen(fd, "r+b") as f:
                end = f.seek(0, 2)
                if offset > end and not gap:
                    return self.reply(409)  # a gap: the app starts this file again from 0
                f.seek(offset)
                f.write(plain)
                if gap:
                    size = f.seek(0, 2)
                else:
                    f.truncate()
                    size = f.tell()
            if offset == 0 and not name.endswith(".tail"):  # a tail file is replaced every few seconds
                print(f"{time.strftime('%H:%M:%S')} receiving {build}/{run}/{name}")
            self.reply(200, f"ok {size}".encode())

    return Handler


class Server(ThreadingHTTPServer):
    """A phone that drops a connection (the app closed, the link went) is no fault to print a trace for."""

    def handle_error(self, request, client_address):
        if not isinstance(sys.exc_info()[1], (ConnectionError, TimeoutError)):
            super().handle_error(request, client_address)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--key", type=Path, default=DEFAULT_KEY)
    ap.add_argument("--new-key", action="store_true", help="write a fresh key file and exit (a new key needs a new app build)")
    ap.add_argument("--bind", default=None, help="address to listen on (default: this PC's tailnet address)")
    ap.add_argument("--port", type=int, default=DEFAULT_PORT)
    ap.add_argument("--map", action="append", default=[], metavar="NAME=DIR")
    ap.add_argument("--file", action="append", default=[], metavar="NAME=PATH")
    ap.add_argument("--exclude", action="append", default=[], metavar="PATTERN",
                    help="file names (shell pattern) to leave out of mapped folders; *.part and *.log always are")
    ap.add_argument("--exclude-dir", action="append", default=[], metavar="NAME",
                    help="folders of this name inside mapped folders are not served (e.g. missing)")
    ap.add_argument("--convert-cache", type=Path, default=None, metavar="DIR",
                    help="the shader library cache: the app may ask for a library it lacks, converted here on request "
                         "(needs --prebake and --converter)")
    ap.add_argument("--prebake", type=Path, default=None, metavar="EXE", help="the converter program (prebake)")
    ap.add_argument("--converter", type=Path, default=None, metavar="DLL", help="the Metal shader converter library")
    ap.add_argument("--archives", default=None, metavar="NAME=DIR",
                    help="keep the phone's pipeline archives sent as NAME/pipelines-*.metalarchive in DIR, "
                         "served as NAME, under the phone's caps")
    ap.add_argument("--uploads", type=Path, default=DEFAULT_UPLOADS)
    ap.add_argument("--originals", type=Path, default=None, metavar="DIR",
                    help="the folder of the title's original files: the app may read ranges of them (read-only, "
                         "confined to DIR) for what a sparse pack lacks; each request is logged under --uploads")
    a = ap.parse_args()
    if a.new_key:
        if a.key.exists():
            sys.exit(f"{a.key} exists: delete it yourself if you really want another key")
        a.key.parent.mkdir(parents=True, exist_ok=True)
        a.key.write_text(secrets.token_hex(32) + "\n")
        print(f"key written to {a.key}; build the app after this so that it carries the same key")
        return
    if not a.key.exists():
        sys.exit(f"no key at {a.key}: run with --new-key once")
    token, enc_key = derive(read_key(a.key))
    bind = a.bind or tailnet_address()
    if bind in ("0.0.0.0", "::", ""):
        sys.exit("refusing to listen on every interface: give the tailnet address")
    maps, files = [], []
    for item in a.map:
        name, _, src = item.partition("=")
        if not name or not Path(src).is_dir():
            sys.exit(f"--map {item}: expected NAME=DIR")
        maps.append((name, Path(src)))
    for item in a.file:
        name, _, src = item.partition("=")
        if not name or not Path(src).is_file():
            sys.exit(f"--file {item}: expected NAME=PATH of an existing file")
        files.append((name, Path(src)))
    archives = None
    if a.archives is not None:
        name, _, src = a.archives.partition("=")
        if not name or "/" in name or not src:
            sys.exit(f"--archives {a.archives}: expected NAME=DIR")
        Path(src).mkdir(parents=True, exist_ok=True)
        archives = Archives(name, Path(src))
        dropped = archives.prune()
        maps.append((name, Path(src)))
        print(f"pipeline archives sent as {name}/pipelines-*.metalarchive are kept in {src} and served"
              + (f" ({len(dropped)} past the caps dropped)" if dropped else ""))
    print("hashing the files on offer (cached after the first time)...")
    tree = Tree(maps, files, a.key.parent / "manifest-cache.json", a.exclude, a.exclude_dir)
    print(f"manifest {tree.id}: {len(tree.entries)} files, {sum(e[1] for e in tree.entries) >> 20} MB")
    a.uploads.mkdir(parents=True, exist_ok=True)
    originals = None
    if a.originals is not None:
        if not a.originals.is_dir():
            sys.exit(f"--originals {a.originals}: not a folder")
        originals = Originals(a.originals, a.uploads / "miss-requests.log")
        print(f"ranges of the original files under {originals.root} are served on request (read-only); "
              f"requests are listed in {originals.log_path}")
    converter = None
    if a.convert_cache is not None:
        if not a.convert_cache.is_dir():
            sys.exit(f"--convert-cache {a.convert_cache}: not a folder")
        if a.prebake is None or a.converter is None:
            sys.exit("--convert-cache needs --prebake EXE and --converter DLL")
        converter = Converter(a.convert_cache, a.prebake, a.converter, a.uploads / "convert-requests.log")
        for what, path in (("--prebake", a.prebake), ("--converter", a.converter)):
            if not path.is_file():
                print(f"  NOTE: {what} {path} is not there now; a convert request fails until it is")
        print(f"shader libraries missing from {converter.cache} are converted on request; "
              f"requests are listed in {converter.log_path}")
    server = Server((bind, a.port), make_handler(tree, token, enc_key, a.uploads, originals, converter, archives))
    print(f"listening on {bind}:{a.port} (tailnet only); uploads go to {a.uploads}; Ctrl+C stops")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
