#!/usr/bin/env python3

import argparse
import os
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import textwrap
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import requests
import urllib3
from bs4 import BeautifulSoup

###############################################################################
# Configuration
###############################################################################

BASE_URL       = "https://storage.lczero.org/files/training_data/test91/"
PARSER_BIN     = Path("target/release/lc0v6-binpack-converter" + (".exe" if sys.platform == "win32" else "")).resolve()
TIMESTAMP_RE   = re.compile(r"(\d{8}-\d{4})")
SPINNER_FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]

HEADERS = {"User-Agent": "Mozilla/5.0 (compatible; lc0-fetcher/1.0)"}

###############################################################################
# Globals
###############################################################################

current_proc: subprocess.Popen | None = None
stop_requested = False
signalled      = False                 # unlike stop_requested, only set by Ctrl+C or a kill
live_progress  = sys.stdout.isatty()   # spinner on a terminal, plain lines in a log
start_time     = time.monotonic()

###############################################################################
# Signal handling
###############################################################################

def handle_signal(signum, frame):
    global stop_requested, signalled, current_proc
    stop_requested = signalled = True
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
        if now - self.last >= (0.15 if live_progress else 15):
            self.last = now
            self.frame = (self.frame + 1) % len(SPINNER_FRAMES)
            pct = f" {100 * self.done / self.total:5.1f}%" if self.total > 0 else ""
            if live_progress:
                print(f"\r{SPINNER_FRAMES[self.frame]} {self.label}{pct}", end="", flush=True)
            else:
                print(f"⬇️  {self.label}{pct}", flush=True)
        return data


def aria2_download(url: str, tar_path: Path, connections: int) -> None:
    """Download with several connections, as the server limits the speed of each one.

    A failed download is kept, so that calling this again resumes it.
    """
    label = f"Downloading {tar_path.name} ({connections} connections)"
    total = int(requests.head(url, headers=HEADERS, timeout=30).headers.get("Content-Length", -1))
    if not Path(f"{tar_path}.aria2").exists():
        tar_path.unlink(missing_ok=True)    # without its control file, gaps can't be told from data
    begin = last = time.monotonic()
    proc  = subprocess.Popen([
        "aria2c", "--quiet", "--console-log-level=error", "--continue=true",
        "--allow-overwrite=true", "--auto-file-renaming=false", "--file-allocation=none",
        f"--split={connections}", f"--max-connection-per-server={connections}",
        "--min-split-size=1M", "--max-tries=5", "--retry-wait=5", "--timeout=60",
        f"--user-agent={HEADERS['User-Agent']}",
        f"--dir={tar_path.parent}", f"--out={tar_path.name}", url,
    ])
    try:
        while proc.poll() is None:
            if stop_requested:
                raise Interrupted
            now = time.monotonic()
            if now - last >= (0.5 if live_progress else 15) and tar_path.exists():
                last = now
                # The file has holes until every segment is done, so count what is on disk
                stat = tar_path.stat()
                done = stat.st_blocks * 512 if hasattr(stat, "st_blocks") else stat.st_size
                pct  = f" {min(100.0, 100 * done / total):5.1f}%" if total > 0 else ""
                print(f"\r⬇️  {label}{pct}" if live_progress else f"⬇️  {label}{pct}",
                      end="" if live_progress else "\n", flush=True)
            time.sleep(0.2)
        if stop_requested:
            raise Interrupted
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
    if proc.returncode != 0:
        raise OSError(f"aria2c exited with {proc.returncode}")
    size = tar_path.stat().st_size
    if total > 0 and size != total:
        tar_path.unlink()
        raise OSError(f"incomplete download: {size} of {total} bytes")
    took = max(time.monotonic() - begin, 0.001)
    print(f"{chr(13) if live_progress else ''}⚡ {tar_path.name}: {size / 1e6:.0f} MB in {took:.0f}s "
          f"({size / 1e6 / took:.1f} MB/s)" + " " * 20, flush=True)


def download_and_extract(url: str, name: str, work_dir: Path, connections: int = 1) -> None:
    """Download a tarball into work_dir/name. With one connection it is
    extracted as it arrives; with more, it is saved first and then deleted.

    Extracts to a .partial directory first, so an interrupted download is
    never mistaken for a complete one.
    """
    label    = f"Downloading {name}.tar"
    partial  = work_dir / f"{name}.partial"
    tar_path = work_dir / f"{name}.tar"
    if connections > 1:
        try:
            aria2_download(url, tar_path, connections)
        except Interrupted:
            tar_path.unlink(missing_ok=True)
            Path(f"{tar_path}.aria2").unlink(missing_ok=True)
            raise
        label = f"Extracting {name}.tar"
    if partial.exists():
        shutil.rmtree(partial)
    partial.mkdir()

    def extract(raw, total: int):
        reader = ProgressReader(raw, total, label)
        with tarfile.open(fileobj=reader, mode="r|", bufsize=1 << 20) as tar:
            for member in tar:
                tar.extract(member, partial, filter="data")
                tar.members.clear()  # don't accumulate headers in memory
        while reader.read(1 << 20):  # drain; also detects truncation
            pass
        if total > 0 and reader.done != total:
            raise OSError(f"incomplete download: {reader.done} of {total} bytes")

    try:
        if connections > 1:
            with open(tar_path, "rb") as f:
                extract(f, tar_path.stat().st_size)
        else:
            with requests.get(url, headers=HEADERS, stream=True, timeout=60) as resp:
                resp.raise_for_status()
                extract(resp.raw, int(resp.headers.get("Content-Length", -1)))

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
        print(f"\r❌ {label}" + " " * 10 if live_progress else f"❌ {label}", flush=True)
        raise
    finally:
        shutil.rmtree(partial, ignore_errors=True)
        if connections > 1:
            tar_path.unlink(missing_ok=True)
    print(f"\r✅ {label}" + " " * 10 if live_progress else f"✅ {label}", flush=True)


class HubStore:
    """Uploads finished binpacks to a Hugging Face dataset and deletes the local copy."""

    def __init__(self, repo: str):
        from huggingface_hub import HfApi   # only needed with --hf-repo

        self.repo = repo
        self.api  = HfApi(token=os.environ.get("HF_TOKEN"))
        self.api.auth_check(repo, repo_type="dataset", write=True)
        self.files = set(self.api.list_repo_files(repo, repo_type="dataset"))

    def upload(self, paths: list[Path]) -> float:
        """Upload several files as one commit, as Hugging Face limits commits per hour.

        Returns the seconds taken. Raises if every attempt fails, keeping the files.
        """
        from huggingface_hub import CommitOperationAdd

        begin = time.monotonic()
        size  = sum(p.stat().st_size for p in paths)
        title = f"Add {paths[0].name}" if len(paths) == 1 else f"Add {len(paths)} binpacks"
        for attempt in range(1, 6):
            try:
                self.api.create_commit(
                    repo_id=self.repo, repo_type="dataset", commit_message=title,
                    operations=[CommitOperationAdd(path_in_repo=p.name, path_or_fileobj=str(p))
                                for p in paths])
                break
            except Exception as e:
                print(f"⚠️  Upload attempt {attempt}/5 of {len(paths)} binpacks: {type(e).__name__}: {e}", flush=True)
                if attempt == 5 or signalled:
                    raise
                # The commit limit is per hour, so the usual short waits are no use against it
                limited = getattr(getattr(e, "response", None), "status_code", None) == 429
                wait    = 900 if limited else 15 * 2 ** (attempt - 1)
                if limited:
                    print(f"🐌 Hugging Face rate limit, trying again in {wait // 60} min", flush=True)
                until = time.monotonic() + wait
                while time.monotonic() < until and not signalled:
                    time.sleep(1)
        for p in paths:
            p.unlink()
        took = time.monotonic() - begin
        print(f"🤗 Uploaded {len(paths)} binpacks in one commit: {size / 1e6:.0f} MB in {took:.0f}s", flush=True)
        return took


def parse_part(text: str) -> tuple[int, int]:
    m = re.fullmatch(r"(\d+)/(\d+)", text)
    if not m or not 1 <= int(m[1]) <= int(m[2]):
        raise argparse.ArgumentTypeError("expected K/N with 1 <= K <= N, e.g. 1/4")
    return int(m[1]), int(m[2])


def timestamp_of(filename: str) -> str | None:
    m = TIMESTAMP_RE.search(filename)
    return m.group(1) if m else None


###############################################################################
# Argument parsing
###############################################################################

parser = argparse.ArgumentParser(
    formatter_class=argparse.RawDescriptionHelpFormatter,
    description="Download lc0 Test91 training data and convert it into binpacks.",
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

          Unattended, uploading the binpacks to Hugging Face (reads HF_TOKEN).
          Rerun the same command to continue where it stopped:
            %(prog)s \\
                --from 20251106-1117 \\
                --hf-repo user/my-binpacks \\
                --prefetch --max-hours 11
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
parser.add_argument("--hf-repo", metavar="USER/NAME",
                    help="Upload the binpacks to this Hugging Face dataset, delete the local copies, "
                         "and skip tarballs whose binpack is already there (needs huggingface_hub "
                         "and a write token in HF_TOKEN)")
parser.add_argument("--commit-minutes", type=float, metavar="M", default=10,
                    help="Collect finished binpacks and upload them as one commit about every M "
                         "minutes (default: 10), as Hugging Face allows 128 commits per hour. "
                         "Needs --hf-repo")
parser.add_argument("--prefetch", action="store_true",
                    help="Download the next tarball while the current one converts")
parser.add_argument("--connections", type=int, metavar="N", default=1, choices=range(1, 17),
                    help="Download each tarball with N connections, 1 to 16 (default: 1). "
                         "More than 1 needs aria2c")
parser.add_argument("--max-hours", type=float, metavar="H",
                    help="Don't start a tarball that is unlikely to finish within H hours")
parser.add_argument("--part", type=parse_part, metavar="K/N",
                    help="Only process every Nth tarball starting at the Kth, to share a range "
                         "between N machines, e.g. 1/4")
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

if args.connections > 1 and not shutil.which("aria2c"):
    print("❌ --connections needs aria2c (apt install aria2)")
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

banner("🌐 Fetching Test91 tarball list")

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

if args.part:
    tarballs = tarballs[args.part[0] - 1::args.part[1]]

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
if args.connections > 1:
    print(f"⬇️  Connections       : {args.connections} per tarball")
if args.syzygy_path:
    print(f"♟️  Syzygy path       : {args.syzygy_path}")
if args.backpropagate_limit is not None:
    print(f"⏪ Backprop limit    : {args.backpropagate_limit}")
elif args.backpropagate:
    print(f"⏪ Backpropagate     : full")
if args.part:
    print(f"🧩 Part              : {args.part[0]} of {args.part[1]}")
if args.max_hours:
    print(f"⏰ Time limit        : {args.max_hours:.1f} h")

hub = None
if args.hf_repo:
    try:
        hub = HubStore(args.hf_repo)
    except Exception as e:
        print(f"\n❌ Can't write to {args.hf_repo}: {type(e).__name__}: {e}")
        sys.exit(1)
    selected = len(tarballs)
    tarballs = [t for t in tarballs if t.removesuffix(".tar") + ".binpack" not in hub.files]
    print(f"🤗 Hugging Face      : {args.hf_repo}")
    print(f"📚 Commits           : one per {args.commit_minutes:g} min")
    print(f"⏭️  Already uploaded  : {selected - len(tarballs)}, leaving {len(tarballs)}")
    if selected and not tarballs:
        print("\n🎉 Everything in this range is already uploaded.")
        sys.exit(0)

if not tarballs:
    print("\n❌ Selected range contains no tarballs.")
    sys.exit(1)

###############################################################################
# Stages
###############################################################################

parser_flags = build_parser_flags()
timings: dict[str, list[float]] = {"download": [], "convert": [], "upload": []}
failed: list[str] = []


def fetch(tarball: str) -> Path | None:
    """Download and extract. Returns None if there is nothing to convert."""
    name         = tarball.removesuffix(".tar")
    url          = f"{BASE_URL}{tarball}"
    extract_path = WORK_DIR / name

    if extract_path.exists():
        print(f"📂 {name} is already extracted.")
    else:
        begin = time.monotonic()
        for attempt in range(1, 4):
            try:
                # Content-Length reveals empty tarballs (10240 bytes) before downloading
                head = requests.head(url, headers=HEADERS, timeout=30)
                if int(head.headers.get("Content-Length", -1)) == 10240:
                    print(f"⏭️  {tarball} is empty (10240 bytes), skipping.")
                    return None
                download_and_extract(url, name, WORK_DIR, args.connections)
                break
            except (requests.RequestException, urllib3.exceptions.HTTPError,
                    tarfile.TarError, OSError) as e:
                print(f"⚠️  Download attempt {attempt}/3 failed: {type(e).__name__}: {e}", flush=True)
                if attempt == 3:
                    raise
                time.sleep(20 * attempt)
        timings["download"].append(time.monotonic() - begin)

    # Verify the directory has .gz files before invoking the parser
    if not any(extract_path.glob("*.gz")):
        print(f"⚠️  No .gz files in {tarball}, nothing to parse.")
        shutil.rmtree(extract_path, ignore_errors=True)
        return None
    return extract_path


def convert(extract_path: Path, binpack_path: Path) -> int:
    """Convert to a temporary name, so a killed run never leaves a truncated .binpack."""
    begin   = time.monotonic()
    partial = binpack_path.with_name(binpack_path.name + ".partial")
    print(f"🧠 Parsing {sum(1 for _ in extract_path.glob('*.gz'))} files via -d flag...", flush=True)
    ret = run([str(PARSER_BIN), *parser_flags, "-o", str(partial), "-d", str(extract_path)])
    if ret == 0:
        partial.replace(binpack_path)
        timings["convert"].append(time.monotonic() - begin)
    else:
        partial.unlink(missing_ok=True)
    return ret


def out_of_time() -> bool:
    if not args.max_hours:
        return False
    slowest = max(timings["convert"], default=0) + max(timings["upload"], default=0)
    return time.monotonic() - start_time + 1.2 * slowest > args.max_hours * 3600


def average(stage: str) -> float:
    return sum(timings[stage]) / len(timings[stage]) if timings[stage] else 0.0

###############################################################################
# Main loop
###############################################################################

if args.prefetch:
    live_progress = False   # a spinner would garble the converter's output

fetcher  = ThreadPoolExecutor(1)
uploader = ThreadPoolExecutor(1)
upload   = None             # (batch, future) of the upload in progress
pending: list[tuple[str, Path]] = []    # (tarball, binpack) waiting for the next commit
last_commit = time.monotonic()
MAX_PENDING_BYTES = 4e9     # commit early beyond this, as Kaggle's output disk is only 20 GB
prefetched = {}             # tarball -> future of its download
finished = 0
failures_in_a_row = 0
timed_out = False


def finish_upload():
    """Wait for the upload in progress. If it failed, its binpacks join the next commit."""
    global upload
    if upload:
        batch, future = upload
        upload = None
        try:
            timings["upload"].append(future.result())
        except Exception as e:
            pending[:0] = batch
            print(f"❌ Upload of {len(batch)} binpacks failed, kept in {OUT_DIR}: {e}", flush=True)


def commit_pending():
    global upload, last_commit
    finish_upload()         # one at a time
    if pending:
        batch = pending[:]
        pending.clear()
        last_commit = time.monotonic()
        upload = batch, uploader.submit(hub.upload, [path for _, path in batch])


def start_upload(tarball: str, path: Path):
    if not hub:
        return
    pending.append((tarball, path))
    if sum(p.stat().st_size for _, p in pending) > MAX_PENDING_BYTES:
        commit_pending()    # waits for the previous upload, so binpacks can't pile up on disk
    elif time.monotonic() - last_commit >= args.commit_minutes * 60 and (not upload or upload[1].done()):
        commit_pending()


for i, tarball in enumerate(tarballs):

    if stop_requested:
        break
    if out_of_time():
        timed_out = True
        break

    name         = tarball.removesuffix(".tar")
    binpack_path = OUT_DIR / f"{name}.binpack"

    banner(f"🚂 [{i + 1}/{len(tarballs)}] Processing {tarball}")

    if binpack_path.exists():
        print("⏭️  Binpack already exists, skipping conversion.")
        start_upload(tarball, binpack_path)
        continue

    try:
        if args.prefetch:
            waited = time.monotonic()
            future = prefetched.pop(tarball, None) or fetcher.submit(fetch, tarball)
            extract_path = future.result()
            waited = time.monotonic() - waited
            if waited > 1:
                print(f"⏳ Waited {waited:.0f}s for the download")
        else:
            extract_path = fetch(tarball)
        error = None
    except Interrupted:
        break
    except Exception as e:
        extract_path, error = None, f"download: {type(e).__name__}: {e}"

    # Line up the next download while this one converts
    if args.prefetch and i + 1 < len(tarballs) and not stop_requested:
        following = tarballs[i + 1]
        if not (OUT_DIR / f"{following.removesuffix('.tar')}.binpack").exists():
            prefetched[following] = fetcher.submit(fetch, following)

    if extract_path:
        ret = convert(extract_path, binpack_path)
        if stop_requested:
            break
        if ret == 0:
            print("🧹 Cleaning up...")
            shutil.rmtree(extract_path, ignore_errors=True)
            start_upload(tarball, binpack_path)
            finished += 1
            failures_in_a_row = 0
            pace = (time.monotonic() - start_time) / finished
            print(f"✅ Finished {tarball}: converted in {timings['convert'][-1]:.0f}s, "
                  f"{pace / 60:.1f} min per tarball overall, "
                  f"about {pace * (len(tarballs) - i - 1) / 3600:.1f} h of work left", flush=True)
        else:
            error = f"parser exit {ret}"

    if error:
        print(f"❌ {tarball} failed ({error})", flush=True)
        failed.append(tarball)
        failures_in_a_row += 1
        if failures_in_a_row == 3:
            print("🛑 Three failures in a row, giving up.")
            break

# Don't sit through a prefetch that won't be used
interrupted    = stop_requested
stop_requested = True
fetcher.shutdown(wait=True, cancel_futures=True)
if hub:
    commit_pending()
    finish_upload()
    failed += [tarball for tarball, _ in pending]

###############################################################################
# Done
###############################################################################

if interrupted:
    print("\n🛑 Stopped by interrupt.")
    sys.exit(130)

if timed_out:
    banner("⏰ Time limit reached, stopping cleanly")
elif failed:
    banner("⚠️  Finished with failures")
else:
    banner("🎉🎉🎉 ALL DONE! 🎉🎉🎉")

print(f"📦 Binpacks generated : {finished} in {(time.monotonic() - start_time) / 3600:.2f} h")
for stage, icon in (("download", "⬇️ "), ("convert", "🧠"), ("upload", "🤗")):
    if timings[stage]:
        print(f"{icon} Average {stage:<11}: {average(stage):.0f}s")
if timed_out:
    print("🔁 Run the same command again to continue")
if failed:
    print(f"❌ Failed ({len(failed)}), will be retried on the next run:")
    for tarball in failed:
        print(f"   {tarball}")
    sys.exit(1)
print("🧹 Workspace cleaned\n")
