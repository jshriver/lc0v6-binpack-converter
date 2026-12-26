#!/usr/bin/env python3

import argparse
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import textwrap
import time
from pathlib import Path

import requests
import urllib3
from bs4 import BeautifulSoup

###############################################################################
# Configuration
###############################################################################

BASE_URL       = "https://storage.lczero.org/files/training_data/test80/"
PARSER_BIN     = Path("target/release/lc0v6-binpack-converter" + (".exe" if sys.platform == "win32" else "")).resolve()
TIMESTAMP_RE   = re.compile(r"(\d{8}-\d{4})")
SPINNER_FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]

HEADERS = {"User-Agent": "Mozilla/5.0 (compatible; lc0-fetcher/1.0)"}

###############################################################################
# Globals
###############################################################################

current_proc: subprocess.Popen | None = None
stop_requested = False

###############################################################################
# Signal handling
###############################################################################

def handle_signal(signum, frame):
    global stop_requested, current_proc
    stop_requested = True
    print("\n🛑 Interrupt received")
    if current_proc and current_proc.poll() is None:
        print("⚡ Stopping active process...")
        current_proc.terminate()
        try:
            current_proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            current_proc.kill()
        current_proc = None

signal.signal(signal.SIGINT,  handle_signal)
signal.signal(signal.SIGTERM, handle_signal)

###############################################################################
# Helpers
###############################################################################

def banner(msg: str):
    line = "═" * 47
    print(f"\n{line}\n{msg}\n{line}")


def run(cmd: list[str]) -> int:
    global current_proc
    current_proc = subprocess.Popen(cmd)
    ret = current_proc.wait()
    current_proc = None
    return ret


class Interrupted(Exception):
    pass


class ProgressReader:
    """File-like wrapper that shows download progress and honours Ctrl+C."""

    def __init__(self, raw, total: int, label: str):
        self.raw, self.total, self.label = raw, total, label
        self.done = 0
        self.frame = 0
        self.last = 0.0

    def read(self, size: int = -1) -> bytes:
        if stop_requested:
            raise Interrupted
        data = self.raw.read(size)
        self.done += len(data)
        now = time.monotonic()
        if now - self.last >= 0.15:
            self.last = now
            self.frame = (self.frame + 1) % len(SPINNER_FRAMES)
            pct = f" {100 * self.done / self.total:5.1f}%" if self.total > 0 else ""
            print(f"\r{SPINNER_FRAMES[self.frame]} {self.label}{pct}", end="", flush=True)
        return data


def download_and_extract(url: str, name: str, work_dir: Path) -> None:
    """Stream a tarball into work_dir/name without saving the tarball.

    Extracts to a .partial directory first, so an interrupted download is
    never mistaken for a complete one.
    """
    label   = f"Downloading {name}.tar"
    partial = work_dir / f"{name}.partial"
    if partial.exists():
        shutil.rmtree(partial)
    partial.mkdir()
    try:
        with requests.get(url, headers=HEADERS, stream=True, timeout=60) as resp:
            resp.raise_for_status()
            total  = int(resp.headers.get("Content-Length", -1))
            reader = ProgressReader(resp.raw, total, label)
            with tarfile.open(fileobj=reader, mode="r|", bufsize=1 << 20) as tar:
                for member in tar:
                    tar.extract(member, partial, filter="data")
                    tar.members.clear()  # don't accumulate headers in memory
            while reader.read(1 << 20):  # drain; also detects truncation
                pass
            if total > 0 and reader.done != total:
                raise OSError(f"incomplete download: {reader.done} of {total} bytes")

        # Antivirus may briefly hold new files open on Windows, blocking the rename
        for attempt in range(10):
            try:
                (partial / name).rename(work_dir / name)
                break
            except PermissionError:
                if attempt == 9:
                    raise
                time.sleep(1)
    except BaseException:
        print(f"\r❌ {label}" + " " * 10)
        raise
    finally:
        shutil.rmtree(partial, ignore_errors=True)
    print(f"\r✅ {label}" + " " * 10)


def timestamp_of(filename: str) -> str | None:
    m = TIMESTAMP_RE.search(filename)
    return m.group(1) if m else None


###############################################################################
# Argument parsing
###############################################################################

parser = argparse.ArgumentParser(
    formatter_class=argparse.RawDescriptionHelpFormatter,
    description="Download lc0 Test90 training data and convert it into binpacks.",
    epilog=textwrap.dedent("""
        Examples:
          Process a range (--from is the older timestamp, --to is the newer one):
            %(prog)s \\
                --from 20251106-1117 \\
                --to   20251107-0917

          Process from a point onward:
            %(prog)s \\
                --from 20251106-1117

          Process up to a point:
            %(prog)s \\
                --to 20251107-0917

          With Syzygy tablebases:
            %(prog)s \\
                --from 20251106-1117 \\
                --syzygy-path /path/to/syzygy

          With backward propagation limit:
            %(prog)s \\
                --from 20251106-1117 \\
                --syzygy-path /path/to/syzygy \\
                --backpropagate-limit 10

          Under WSL, keep the thousands of extracted .gz files off the
          Windows drive (they are read back once each and then deleted):
            %(prog)s \\
                --from 20251106-1117 \\
                --work-dir ~/lc0-work \\
                --out-dir  /mnt/e/binpacks
    """),
)
parser.add_argument("--from", dest="from_ts", metavar="TIMESTAMP",
                    help="Start timestamp, e.g. 20251106-1117 (inclusive)")
parser.add_argument("--to", dest="to_ts", metavar="TIMESTAMP",
                    help="End timestamp, e.g. 20251107-0917 (inclusive)")
parser.add_argument("--syzygy-path", metavar="PATHS",
                    help="Colon-separated Syzygy tablebase directories (passed through to parser)")
parser.add_argument("--work-dir", metavar="DIR", default=".",
                    help="Where tarballs are extracted (default: current directory). "
                         "Under WSL, point this at a native Linux path such as "
                         "~/lc0-work rather than a /mnt/<drive> path: creating and "
                         "re-reading ~7000 small files per tarball across the 9p "
                         "bridge costs several times what the conversion itself does.")
parser.add_argument("--out-dir", metavar="DIR", default=".",
                    help="Where .binpack files are written (default: current directory)")
parser.add_argument("--jobs", "-j", type=int, metavar="N",
                    help="Converter worker threads (default: one per CPU)")
parser.add_argument("--backpropagate", action="store_true",
                    help="Propagate first Syzygy hit backward to move 1 (requires --syzygy-path)")
parser.add_argument("--backpropagate-limit", type=int, metavar="N",
                    help="Like --backpropagate but only patches N plies before the hit (implies --backpropagate)")
args = parser.parse_args()

if not args.from_ts and not args.to_ts:
    parser.print_help()
    sys.exit(2)

###############################################################################
# Sanity checks
###############################################################################

if not PARSER_BIN.exists():
    print(f"❌ Parser binary not found: {PARSER_BIN}")
    sys.exit(1)

WORK_DIR = Path(args.work_dir).expanduser().resolve()
OUT_DIR  = Path(args.out_dir).expanduser().resolve()
WORK_DIR.mkdir(parents=True, exist_ok=True)
OUT_DIR.mkdir(parents=True, exist_ok=True)

if args.backpropagate and not args.syzygy_path:
    print("❌ --backpropagate requires --syzygy-path")
    sys.exit(1)

if args.backpropagate_limit and not args.syzygy_path:
    print("❌ --backpropagate-limit requires --syzygy-path")
    sys.exit(1)

###############################################################################
# Build reusable parser flags
###############################################################################

def build_parser_flags() -> list[str]:
    flags = ["--summary"]
    if args.jobs:
        flags += ["--jobs", str(args.jobs)]
    if args.syzygy_path:
        flags += ["--syzygy-path", args.syzygy_path]
    if args.backpropagate_limit is not None:
        flags += ["--backpropagate-limit", str(args.backpropagate_limit)]
    elif args.backpropagate:
        flags.append("--backpropagate")
    return flags

###############################################################################
# Fetch tarball list
###############################################################################

banner("🌐 Fetching Test80 tarball list")

resp = requests.get(BASE_URL, headers=HEADERS, timeout=30)
resp.raise_for_status()

soup = BeautifulSoup(resp.text, "html.parser")
tarballs = sorted(
    (a["href"] for a in soup.find_all("a", href=re.compile(r"\.tar$")))
)

if not tarballs:
    print("❌ No tarballs found.")
    sys.exit(1)

###############################################################################
# Validate range boundaries
###############################################################################

timestamps = [timestamp_of(t) for t in tarballs]

if args.from_ts and args.from_ts not in timestamps:
    print(f"❌ --from timestamp not found:\n   {args.from_ts}")
    sys.exit(1)

if args.to_ts and args.to_ts not in timestamps:
    print(f"❌ --to timestamp not found:\n   {args.to_ts}")
    sys.exit(1)

###############################################################################
# Range filtering
###############################################################################

if args.from_ts or args.to_ts:
    start = timestamps.index(args.from_ts) if args.from_ts else 0
    end   = timestamps.index(args.to_ts)   if args.to_ts   else len(tarballs) - 1
    tarballs = tarballs[start:end + 1]

###############################################################################
# Summary
###############################################################################

banner("📋 Processing Summary")
print(f"📦 Tarballs selected : {len(tarballs)}")
if args.from_ts:
    print(f"📍 From              : {args.from_ts}")
if args.to_ts:
    print(f"🏁 To                : {args.to_ts}")
print(f"📁 Work dir          : {WORK_DIR}")
print(f"💾 Output dir        : {OUT_DIR}")
if args.jobs:
    print(f"🧵 Worker threads    : {args.jobs}")
if args.syzygy_path:
    print(f"♟️  Syzygy path       : {args.syzygy_path}")
if args.backpropagate_limit is not None:
    print(f"⏪ Backprop limit    : {args.backpropagate_limit}")
elif args.backpropagate:
    print(f"⏪ Backpropagate     : full")

if not tarballs:
    print("\n❌ Selected range contains no tarballs.")
    sys.exit(1)

###############################################################################
# Main loop
###############################################################################

parser_flags = build_parser_flags()

for tarball in tarballs:

    if stop_requested:
        print("\n🛑 Stopping due to interrupt.")
        sys.exit(130)

    name         = tarball.removesuffix(".tar")
    url          = f"{BASE_URL}{tarball}"
    extract_path = WORK_DIR / name
    binpack_path = OUT_DIR / f"{name}.binpack"

    banner(f"🚂 Processing {tarball}")

    # Skip
    if binpack_path.exists():
        print("⏭️  Binpack already exists, skipping.")
        continue

    # Download + extract (streamed, no tarball saved to disk)
    if not extract_path.exists():
        # Check Content-Length to detect empty tarballs (10240 bytes) before downloading
        head = requests.head(url, headers=HEADERS, timeout=30)
        content_length = int(head.headers.get("Content-Length", -1))
        if content_length == 10240:
            print("⏭️  Tarball is empty (10240 bytes), skipping.")
            continue

        try:
            download_and_extract(url, name, WORK_DIR)
        except Interrupted:
            print("🛑 Stopping due to interrupt.")
            sys.exit(130)
        except (requests.RequestException, urllib3.exceptions.HTTPError,
                tarfile.TarError, OSError) as e:
            print(f"❌ Download/extract failed: {type(e).__name__}: {e}")
            sys.exit(1)
    else:
        print("📂 Already extracted.")

    # Verify the directory has .gz files before invoking the parser
    gz_files = list(extract_path.glob("*.gz"))
    if not gz_files:
        print("⚠️  No .gz files found, nothing to parse.")
        shutil.rmtree(extract_path, ignore_errors=True)
        continue

    print(f"🧠 Parsing {len(gz_files)} files via -d flag...")

    ret = run([
        str(PARSER_BIN),
        *parser_flags,
        "-o", str(binpack_path),
        "-d", str(extract_path),
    ])
    if ret != 0:
        print(f"❌ Parser failed (exit {ret})")
        sys.exit(ret)

    # Cleanup
    print("🧹 Cleaning up...")
    shutil.rmtree(extract_path, ignore_errors=True)

    print(f"✅ Finished {tarball}")

###############################################################################
# Done
###############################################################################

banner("🎉🎉🎉 ALL DONE! 🎉🎉🎉")
print("🧠 Parsing complete")
print("📦 Binpacks generated")
print("🧹 Workspace cleaned\n")
