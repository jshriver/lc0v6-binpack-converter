// Copyright (C) 2026 Joshua Shriver <jshriver@gmail.com>
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://gnu.org>.
mod binpack;
mod fen;
mod moves;
mod printer;
mod progress;
mod record;
mod syzygy;

use record::{V6Record, RECORD_SIZE};
use printer::{Verbosity, print_record};
use binpack::{BackpropMode, BinpackWriter, GameBuffer, Pushed};
use progress::Progress;
use syzygy::{SyzygyProber, TableInventory};

use std::{
    collections::{BTreeMap, HashMap},
    env,
    fs::File,
    io::{self, BufReader, Read},
    path::PathBuf,
    process,
    sync::{Condvar, Mutex},
    thread,
};

use flate2::read::GzDecoder;

const INPUT_CLASSICAL: u32 = 1;
const PROGRESS_INTERVAL: usize = 1000;

// ── Args ──────────────────────────────────────────────────────────────────────

struct Args {
    files:         Vec<PathBuf>,
    verbosity:     Option<Verbosity>,
    limit:         Option<usize>,
    skip:          usize,
    summary:       bool,
    output:        Option<PathBuf>,
    syzygy_path:   Option<PathBuf>,
    /// Worker threads for the bulk conversion path. Always 1 for the
    /// inspection modes — see `use_parallel`.
    jobs:          usize,
    /// Read tablebases with `pread` instead of memory maps. Slow, but it
    /// turns an I/O error into an error rather than a SIGBUS.
    no_mmap:       bool,
    /// Resolved once during arg parsing from `--backpropagate` and
    /// `--backpropagate-limit` — see `resolve_backprop_mode` for the
    /// precedence rule between the two flags.
    backprop_mode: BackpropMode,
    _input_dir:    Option<PathBuf>,
}

fn usage(prog: &str) -> ! {
    eprintln!(
        "Usage: {prog} [OPTIONS] [<file> ...]\n\
         \n\
         OPTIONS:\n\
           -b, --brief                One-line summary per record\n\
           -n, --normal               Key fields per record\n\
           -f, --full                 All fields including policy and planes\n\
           -l, --limit N              Only process the first N records\n\
           -s, --skip N               Skip the first N records\n\
           --summary                  Print aggregate statistics at the end\n\
           -o, --output <file>        Export to .binpack file\n\
           -j, --jobs N               Worker threads for conversion\n\
                                      (default: number of CPUs). Games are\n\
                                      independent, so this scales nearly\n\
                                      linearly and also hides per-file I/O\n\
                                      latency. Forced to 1 by -b/-n/-f,\n\
                                      --limit and --skip.\n\
           -d, --input-dir <dir>      Process all .gz files in a directory.\n\
                                      Avoids shell glob limits on Windows/Linux.\n\
                                      Can be combined with explicit file args.\n\
           --syzygy-path <paths>      Colon-separated (semicolon on Windows) list\n\
                                      of Syzygy tablebase directories.\n\
                                      Positions within reach of the loaded\n\
                                      tables are probed; the first hit\n\
                                      overrides result_q and is propagated\n\
                                      forward through the game.\n\
           --backpropagate            Also propagate the first Syzygy hit\n\
                                      backward to move 1 (requires --syzygy-path).\n\
                                      Without this flag only forward propagation\n\
                                      (hit ply → end of game) is applied.\n\
           --no-mmap                  Read Syzygy tables with ordinary read\n\
                                      syscalls instead of memory maps.\n\
                                      Memory mapping is the default and is\n\
                                      dramatically faster — the table reader\n\
                                      issues roughly one syscall per *byte*\n\
                                      otherwise — but it turns a tablebase\n\
                                      I/O error (unplugged drive, edited\n\
                                      file) into a SIGBUS instead of a clean\n\
                                      error. Use this if that matters.\n\
           --backpropagate-limit N    Like --backpropagate, but only patches the\n\
                                      N plies immediately before the hit instead\n\
                                      of going all the way back to move 1. Implies\n\
                                      --backpropagate is enabled on its own — you\n\
                                      don't need both. If both are given, the\n\
                                      limit wins (backprop is capped at N plies).\n\
                                      Bounds the assumption that the game's result\n\
                                      was already decided arbitrarily far before\n\
                                      the TB hit, which becomes less reliable the\n\
                                      further back you go.\n\
           -h, --help                 Show this help\n\
         \n\
         Without -b/-n/-f, shows a live progress bar instead of per-record output.\n\
         Both raw binary and gzip-compressed (.gz) files are supported.\n\
         Non-classical (FRC/variant) records are always skipped.\n\
         \n\
         EXAMPLES:\n\
           # Process a whole directory (no glob needed)\n\
           {prog} -d /data/training -o out.binpack\n\
           # Windows - no more PowerShell glob workarounds\n\
           {prog} -d C:\\training\\run1 -o out.binpack\n\
           # Export with Syzygy result correction\n\
           {prog} -d /data/training -o out.binpack --syzygy-path /tb/syzygy\n\
           # Export with full back+forward propagation\n\
           {prog} -d /data/training -o out.binpack --syzygy-path /tb/syzygy --backpropagate\n\
           # Export with backprop capped at 30 plies before each TB hit\n\
           {prog} -d /data/training -o out.binpack --syzygy-path /tb/syzygy --backpropagate-limit 30\n\
           # Inspect first 10 records of a single file\n\
           {prog} --normal --limit 10 game.gz\n\
           # Pin the conversion to 8 worker threads\n\
           {prog} -d /data/training -o out.binpack -j 8\n\
           # Mix directory and explicit files\n\
           {prog} -d /data/training extra1.gz extra2.gz -o out.binpack"
    );
    process::exit(1);
}

fn parse_args() -> Args {
    let raw: Vec<String> = env::args().collect();
    let prog = raw.first().map(String::as_str).unwrap_or("lc0_parser");

    let mut files             = Vec::new();
    let mut verbosity         = None;
    let mut limit             = None;
    let mut skip              = 0usize;
    let mut summary           = false;
    let mut output            = None;
    let mut syzygy_path       = None;
    let mut backpropagate     = false;
    let mut backpropagate_lim: Option<u16> = None;
    let mut input_dir         = None;
    let mut jobs              = None;
    let mut no_mmap           = false;

    let mut i = 1;
    while i < raw.len() {
        match raw[i].as_str() {
            "-h" | "--help"   => usage(prog),
            "-b" | "--brief"  => verbosity = Some(Verbosity::Brief),
            "-n" | "--normal" => verbosity = Some(Verbosity::Normal),
            "-f" | "--full"   => verbosity = Some(Verbosity::Full),
            "--summary"       => summary = true,
            "--backpropagate" => backpropagate = true,
            "--no-mmap"       => no_mmap = true,
            "-j" | "--jobs"   => {
                i += 1;
                jobs = Some(raw.get(i)
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|n| *n > 0)
                    .unwrap_or_else(|| { eprintln!("--jobs needs a positive integer"); process::exit(1); }));
            }
            "--backpropagate-limit" => {
                i += 1;
                backpropagate_lim = Some(raw.get(i)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| { eprintln!("--backpropagate-limit needs an integer (plies)"); process::exit(1); }));
            }
            "-l" | "--limit"  => {
                i += 1;
                limit = Some(raw.get(i)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| { eprintln!("--limit needs an integer"); process::exit(1); }));
            }
            "-s" | "--skip"   => {
                i += 1;
                skip = raw.get(i)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| { eprintln!("--skip needs an integer"); process::exit(1); });
            }
            "-o" | "--output" => {
                i += 1;
                output = Some(PathBuf::from(raw.get(i).unwrap_or_else(|| {
                    eprintln!("--output needs a filename"); process::exit(1);
                })));
            }
            "--syzygy-path" => {
                i += 1;
                syzygy_path = Some(PathBuf::from(raw.get(i).unwrap_or_else(|| {
                    eprintln!("--syzygy-path needs a directory"); process::exit(1);
                })));
            }
            "-d" | "--input-dir" => {
                i += 1;
                input_dir = Some(PathBuf::from(raw.get(i).unwrap_or_else(|| {
                    eprintln!("--input-dir needs a directory"); process::exit(1);
                })));
            }
            other if other.starts_with('-') => {
                eprintln!("Unknown option: {other}");
                usage(prog);
            }
            path => files.push(PathBuf::from(path)),
        }
        i += 1;
    }

    // Expand --input-dir: collect all .gz files, sorted for determinism.
    if let Some(ref dir) = input_dir {
        match std::fs::read_dir(dir) {
            Ok(entries) => {
                let mut dir_files: Vec<PathBuf> = entries
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| {
                        p.extension()
                            .and_then(|ext| ext.to_str())
                            .map(|ext| ext.eq_ignore_ascii_case("gz"))
                            .unwrap_or(false)
                    })
                    .collect();
                dir_files.sort();
                if dir_files.is_empty() {
                    eprintln!("Warning: no .gz files found in {}", dir.display());
                } else {
                    eprintln!("📂 Found {} .gz files in {}", dir_files.len(), dir.display());
                }
                files.extend(dir_files);
            }
            Err(e) => {
                eprintln!("❌ Cannot read --input-dir {}: {e}", dir.display());
                process::exit(1);
            }
        }
    }

    if files.is_empty() {
        eprintln!("Error: no input files specified. Use -d <dir> or pass files directly.");
        usage(prog);
    }

    let backprop_mode = resolve_backprop_mode(backpropagate, backpropagate_lim);

    if backprop_mode.is_enabled() && syzygy_path.is_none() {
        eprintln!("Warning: --backpropagate/--backpropagate-limit has no effect without --syzygy-path.");
    }

    let jobs = jobs.unwrap_or_else(default_jobs);

    Args {
        files, verbosity, limit, skip, summary, output, syzygy_path,
        jobs, no_mmap, backprop_mode, _input_dir: input_dir,
    }
}

/// Default worker count: one per CPU. Conversion is a mix of gzip
/// inflation (CPU) and tablebase page faults (latency), so oversubscribing
/// buys little and undersubscribing leaves the disk at queue depth 1.
fn default_jobs() -> usize {
    thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

impl Args {
    /// Whether to run the multi-threaded path.
    ///
    /// The inspection modes stay single-threaded on purpose: `--skip` and
    /// `--limit` count records across file boundaries, and `-b/-n/-f`
    /// stream per-record output that only means anything in order. The
    /// bulk conversion path has neither constraint.
    fn use_parallel(&self) -> bool {
        self.jobs > 1
            && self.verbosity.is_none()
            && self.limit.is_none()
            && self.skip == 0
            && self.files.len() > 1
    }

    /// Whether the policy array needs decoding — only the printers read it.
    fn want_policy(&self) -> bool {
        self.verbosity.is_some()
    }
}

/// Resolve `--backpropagate` and `--backpropagate-limit` into a single
/// `BackpropMode`, per this precedence:
///   - limit given (regardless of `--backpropagate`) → `Limited(n)`.
///     `--backpropagate-limit` alone is sufficient to enable backprop;
///     you don't need `--backpropagate` too. If both are given, the
///     limit wins — it's strictly more specific than "unlimited".
///   - `--backpropagate` alone (no limit)            → `Unlimited`.
///   - neither flag                                  → `Off`.
fn resolve_backprop_mode(backpropagate: bool, limit: Option<u16>) -> BackpropMode {
    match limit {
        Some(n) => BackpropMode::Limited(n),
        None if backpropagate => BackpropMode::Unlimited,
        None => BackpropMode::Off,
    }
}

// ── Stats ─────────────────────────────────────────────────────────────────────

/// Running sum of an `f64`-accumulated field that tolerates `NaN` inputs.
///
/// A naive running sum (`sum += x`) is permanently poisoned by a single
/// `NaN`: `NaN + anything` is `NaN`, so one bad record turns the average
/// for the entire run into `NaN`, silently discarding every other record's
/// contribution. `orig_q`/`orig_d`/`orig_m` are documented as "may be NaN
/// if not cached" in `record.rs`, and in practice `root_q`/`root_d` and
/// other fields can carry `NaN` too — so every averaged field in `Stats`
/// uses this type instead of a bare `f64` sum.
///
/// `NaN` inputs are excluded from both the sum and the count, so the
/// average is computed only over the records that actually had a valid
/// value, and `nan_count` reports how many were excluded.
#[derive(Default, Clone, Copy)]
struct NanSafeSum {
    sum:       f64,
    valid:     usize,
    nan_count: usize,
}

impl NanSafeSum {
    fn add(&mut self, x: f64) {
        if x.is_nan() {
            self.nan_count += 1;
        } else {
            self.sum   += x;
            self.valid += 1;
        }
    }

    /// Fold another partial sum in. Addition of the components is exactly
    /// what sequential accumulation would have done, modulo float addition
    /// order — which is why the summary is an average and not a checksum.
    fn merge(&mut self, other: &NanSafeSum) {
        self.sum       += other.sum;
        self.valid     += other.valid;
        self.nan_count += other.nan_count;
    }

    /// Average over valid (non-NaN) samples only, or `None` if every
    /// sample seen so far was `NaN` (avoids a 0/0 division producing
    /// `NaN` again).
    fn mean(&self) -> Option<f64> {
        if self.valid == 0 { None } else { Some(self.sum / self.valid as f64) }
    }
}

#[derive(Default)]
struct Stats {
    total_records:  usize,
    skipped_frc:    usize,
    total_visits:   u64,
    root_q:         NanSafeSum,
    root_d:         NanSafeSum,
    plies_left:     NanSafeSum,
    policy_kld:     NanSafeSum,
    adjudicated:    usize,
    proven_best:    usize,
    version_counts: HashMap<u32, usize>,
    format_counts:  HashMap<u32, usize>,
}

impl Stats {
    /// Fold a worker's per-file stats into the run totals.
    fn merge(&mut self, other: &Stats) {
        self.total_records += other.total_records;
        self.skipped_frc   += other.skipped_frc;
        self.total_visits  += other.total_visits;
        self.root_q.merge(&other.root_q);
        self.root_d.merge(&other.root_d);
        self.plies_left.merge(&other.plies_left);
        self.policy_kld.merge(&other.policy_kld);
        self.adjudicated += other.adjudicated;
        self.proven_best += other.proven_best;
        for (k, v) in &other.version_counts {
            *self.version_counts.entry(*k).or_insert(0) += v;
        }
        for (k, v) in &other.format_counts {
            *self.format_counts.entry(*k).or_insert(0) += v;
        }
    }

    fn update(&mut self, rec: &V6Record) {
        self.total_records += 1;
        self.total_visits  += rec.visits as u64;
        self.root_q.add(rec.root_q as f64);
        self.root_d.add(rec.root_d as f64);
        self.plies_left.add(rec.plies_left as f64);
        self.policy_kld.add(rec.policy_kld as f64);
        if rec.game_adjudicated() { self.adjudicated += 1; }
        if rec.best_q_is_proven() { self.proven_best += 1; }
        *self.version_counts.entry(rec.version).or_insert(0) += 1;
        *self.format_counts.entry(rec.input_format).or_insert(0) += 1;
    }

    /// Print one "Avg <label> : <value>" line, or a clear placeholder plus
    /// a NaN-skip count if every sample for that field was `NaN`.
    fn print_avg_line(label: &str, field: &NanSafeSum, fmt_value: impl Fn(f64) -> String) {
        match field.mean() {
            Some(m) => {
                if field.nan_count > 0 {
                    println!(
                        "║ {label:<18}: {} (skipped {} NaN of {})",
                        fmt_value(m), field.nan_count, field.valid + field.nan_count
                    );
                } else {
                    println!("║ {label:<18}: {}", fmt_value(m));
                }
            }
            None => {
                println!(
                    "║ {label:<18}: N/A (all {} records had NaN)",
                    field.nan_count
                );
            }
        }
    }

    fn print(&self) {
        let n = self.total_records as f64;
        let sep = "═".repeat(60);
        println!("\n╔{sep}");
        println!("║ Summary");
        println!("╠{sep}");
        println!("║ Total records     : {}", self.total_records);
        if self.skipped_frc > 0 {
            println!("║ Skipped (FRC/var) : {}", self.skipped_frc);
        }
        println!("║ Total visits      : {}", self.total_visits);
        if self.total_records > 0 {
            println!("║ Avg visits/record : {:.1}", self.total_visits as f64 / n);
            Self::print_avg_line("Avg root Q", &self.root_q, |v| format!("{v:+.4}"));
            Self::print_avg_line("Avg root D", &self.root_d, |v| format!("{v:.4}"));
            Self::print_avg_line("Avg plies left", &self.plies_left, |v| format!("{v:.1}"));
            Self::print_avg_line("Avg policy KLD", &self.policy_kld, |v| format!("{v:.6}"));
            println!("║ Adjudicated       : {} ({:.1}%)", self.adjudicated,
                     self.adjudicated as f64 / n * 100.0);
            println!("║ Proven best move  : {} ({:.1}%)", self.proven_best,
                     self.proven_best as f64 / n * 100.0);
        }
        println!("║ Versions seen     : {:?}", self.version_counts);
        println!("║ Input formats     : {:?}", self.format_counts);
        println!("╚{sep}");
    }
}

// ── Reader ────────────────────────────────────────────────────────────────────

fn open_reader(path: &PathBuf) -> io::Result<Box<dyn Read>> {
    let file = File::open(path)?;
    let is_gz = path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("gz"))
        .unwrap_or(false);
    if is_gz {
        Ok(Box::new(BufReader::new(GzDecoder::new(file))))
    } else {
        Ok(Box::new(BufReader::new(file)))
    }
}

// ── Per-file conversion ───────────────────────────────────────────────────────

/// A diagnostic raised while converting one file.
///
/// Held as data rather than printed on the spot so the parallel path can
/// emit it in input-file order, numbered exactly as the serial path would
/// have numbered it. Workers do not know their run-wide record offset;
/// the driver supplies it in `render`.
enum Warn {
    /// Record bytes did not parse at all.
    Unparseable,
    /// Record carried an unexpected `version` field.
    Version(u32),
    /// File ended part-way through a record.
    Trailing(usize),
    /// Conversion to a binpack entry failed (only reported with -b/-n/-f).
    Binpack(String),
}

impl Warn {
    fn render(&self, rec_idx: usize) -> String {
        match self {
            Warn::Unparseable => format!("Could not parse record #{rec_idx}"),
            Warn::Version(v)  => format!("Record #{rec_idx} has version {v} (expected 6)"),
            Warn::Trailing(n) => format!("Trailing {n} bytes (expected {RECORD_SIZE}), skipping."),
            Warn::Binpack(e)  => format!("Binpack error at #{rec_idx}: {e}"),
        }
    }
}

/// The run-wide context that only the single-threaded path can supply.
///
/// `--skip` and `--limit` are defined over the whole run rather than per
/// file, and `-b/-n/-f` label each record with its run-wide index — none
/// of which a worker thread can know while other files are still in
/// flight. The parallel path passes `None`; the driver then numbers each
/// file's diagnostics from the record counts of the files before it, which
/// comes to the same thing.
#[derive(Clone, Copy)]
struct Inspect {
    skip:       usize,
    limit:      Option<usize>,
    verbosity:  Option<Verbosity>,
    /// Run-wide index of this file's first record.
    base_index: usize,
    /// Records handed to the writer before this file started.
    base_shown: usize,
}

/// Everything converting one file produced, ready to be applied in order.
///
/// Workers touch neither the writer, the run totals nor the terminal: it
/// all comes back through here so the driver can apply it in input-file
/// order. That is what keeps a parallel run byte-identical to a serial one.
struct FileOutcome {
    filename:      String,
    /// Converted entries, or `None` when there is no `--output` to write to
    /// and conversion was therefore skipped entirely.
    game:          Option<GameBuffer>,
    /// Stats for this file. Only `skipped_frc` is populated unless
    /// `--summary` was given.
    stats:         Stats,
    /// Records read, including ones skipped as FRC or unparseable. This is
    /// what the run-wide record index advances by.
    records_read:  usize,
    /// Records that reached the writer.
    records_shown: usize,
    /// Diagnostics, keyed by record index within this file.
    warnings:      Vec<(usize, Warn)>,
    /// Read failure, reported in file order rather than thrown.
    io_error:      Option<String>,
}

/// Read one `.gz` (or raw) file and convert every record in it.
///
/// Pure with respect to everything shared: the only thing borrowed is the
/// prober, which is immutable and `Sync`. Safe to call from several
/// threads at once on different files.
fn convert_file(
    path:    &PathBuf,
    args:    &Args,
    prober:  &SyzygyProber,
    inspect: Option<Inspect>,
) -> FileOutcome {
    let filename = path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("?")
        .to_string();

    let mut out = FileOutcome {
        filename,
        game:          args.output.is_some().then(GameBuffer::new),
        stats:         Stats::default(),
        records_read:  0,
        records_shown: 0,
        warnings:      Vec::new(),
        io_error:      None,
    };

    let mut reader = match open_reader(path) {
        Ok(r)  => r,
        Err(e) => { out.io_error = Some(e.to_string()); return out; }
    };

    let mut buf      = vec![0u8; RECORD_SIZE];
    let mut ply: u16 = 0;

    loop {
        // --limit counts records across the whole run, not per file.
        if let Some(i) = inspect {
            if let Some(lim) = i.limit {
                if i.base_shown + out.records_shown >= lim { break; }
            }
        }

        let mut total_read = 0;
        loop {
            match reader.read(&mut buf[total_read..]) {
                Ok(0)  => break,
                Ok(n)  => total_read += n,
                Err(e) => {
                    // Keep what we already converted — it is a complete
                    // prefix of a real game — and report the failure.
                    out.io_error = Some(e.to_string());
                    return out;
                }
            }
            if total_read == RECORD_SIZE { break; }
        }
        if total_read == 0 { break; }
        if total_read < RECORD_SIZE {
            out.warnings.push((out.records_read, Warn::Trailing(total_read)));
            break;
        }

        let rec = match V6Record::from_bytes(&buf, args.want_policy()) {
            Some(r) => r,
            None    => {
                out.warnings.push((out.records_read, Warn::Unparseable));
                out.records_read += 1;
                ply = ply.saturating_add(1);
                continue;
            }
        };

        // Always skip non-classical (FRC/variant) records.
        if rec.input_format != INPUT_CLASSICAL {
            out.stats.skipped_frc += 1;
            out.records_read += 1;
            ply = ply.saturating_add(1);
            continue;
        }

        let local_idx = out.records_read;
        out.records_read += 1;
        let rec_ply = ply;
        ply = ply.saturating_add(1);

        // Run-wide index, used for --skip and for labelling output.
        let rec_idx = inspect.map_or(local_idx, |i| i.base_index + local_idx);
        if rec_idx < inspect.map_or(0, |i| i.skip) { continue; }

        if rec.version != 6 {
            out.warnings.push((local_idx, Warn::Version(rec.version)));
        }

        if args.summary { out.stats.update(&rec); }

        if let Some(v) = inspect.and_then(|i| i.verbosity) {
            print_record(rec_idx, &out.filename, &rec, v);
        }

        if let Some(game) = out.game.as_mut() {
            match game.push_record(&rec, rec_ply, prober) {
                Ok(Pushed::Buffered)   => {}
                Ok(Pushed::Skipped(e)) => {
                    // As before, only surfaced in the inspection modes —
                    // the count still reaches the progress bar and the
                    // final summary via the writer's skip counter.
                    if args.verbosity.is_some() {
                        out.warnings.push((local_idx, Warn::Binpack(e.to_string())));
                    }
                }
                Err(e) => {
                    out.io_error = Some(format!("binpack: {e}"));
                    break;
                }
            }
        }

        out.records_shown += 1;
    }

    out
}

// ── Applying results in order ─────────────────────────────────────────────────

/// Fold one converted file into the run: print its diagnostics, add its
/// stats, write its game, refresh the progress bar.
///
/// Called in input-file order on the main thread, by both drivers.
#[allow(clippy::too_many_arguments)]
fn apply_outcome(
    outcome:     FileOutcome,
    args:        &Args,
    global_base: &mut usize,
    shown:       &mut usize,
    stats:       &mut Stats,
    writer:      &mut Option<BinpackWriter>,
    prog:        &mut Option<Progress>,
    last_render: &mut usize,
) {
    if let Some(p) = prog.as_mut() {
        p.set_file(&outcome.filename);
    }

    for (local, warn) in &outcome.warnings {
        eprintln!("\n  ⚠️  {}", warn.render(*global_base + local));
    }
    if let Some(e) = &outcome.io_error {
        eprintln!("\n❌ Error reading {}: {e}", outcome.filename);
    }

    *global_base += outcome.records_read;
    *shown       += outcome.records_shown;
    // Only `skipped_frc` is set unless --summary, so this is correct either way.
    stats.merge(&outcome.stats);

    if let Some(game) = outcome.game {
        if let Some(w) = writer.as_mut() {
            if let Err(e) = w.write_game(game, args.backprop_mode) {
                eprintln!("  ⚠️  Error writing game for {}: {e}", outcome.filename);
            }
        }
    }

    if let Some(p) = prog.as_mut() {
        if *shown >= *last_render + PROGRESS_INTERVAL {
            *last_render = *shown;
            let (written, skipped_err) = writer.as_ref()
                .map(|w| (w.written(), w.skipped()))
                .unwrap_or((0, 0));
            p.update(*shown, written, stats.skipped_frc, skipped_err);
        }
    }
}

// ── Drivers ───────────────────────────────────────────────────────────────────

/// Single-threaded path: supports `--skip`, `--limit` and per-record output.
fn run_serial(
    args:   &Args,
    stats:  &mut Stats,
    writer: &mut Option<BinpackWriter>,
    prober: &SyzygyProber,
    prog:   &mut Option<Progress>,
) {
    let mut global_base = 0usize;
    let mut shown       = 0usize;
    let mut last_render = 0usize;

    for path in &args.files {
        if let Some(lim) = args.limit {
            if shown >= lim { break; }
        }

        if prog.is_none() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
            eprintln!("📂 {name}");
        }

        let inspect = Inspect {
            skip:       args.skip,
            limit:      args.limit,
            verbosity:  args.verbosity,
            base_index: global_base,
            base_shown: shown,
        };
        let outcome = convert_file(path, args, prober, Some(inspect));
        apply_outcome(outcome, args, &mut global_base, &mut shown,
                      stats, writer, prog, &mut last_render);
    }
}

/// Multi-threaded path: `args.jobs` workers convert whole games in
/// parallel while the main thread writes them out in input order.
///
/// Games are completely independent — one `.gz` file is one game — so the
/// only serialisation point is the writer. Parallelism matters here for
/// two different reasons: gzip inflation and FEN/position work are pure
/// CPU, and Syzygy probes are high-latency random reads that a single
/// thread can only issue one at a time, leaving the drive at queue depth 1
/// no matter how fast it is.
fn run_parallel(
    args:   &Args,
    stats:  &mut Stats,
    writer: &mut Option<BinpackWriter>,
    prober: &SyzygyProber,
    prog:   &mut Option<Progress>,
) {
    /// Files claimed but not yet written. Workers park rather than run
    /// further ahead than this, so one slow game at the front of the queue
    /// cannot let everyone else pile finished games up in memory.
    const INFLIGHT_PER_JOB: usize = 4;

    struct Shared {
        /// Next file index no worker has claimed.
        next:     usize,
        /// Next file index the main thread wants to write.
        write_at: usize,
        /// Finished files waiting for their turn.
        done:     BTreeMap<usize, FileOutcome>,
    }

    let files        = &args.files;
    let jobs         = args.jobs.min(files.len()).max(1);
    let max_inflight = jobs * INFLIGHT_PER_JOB;

    let shared = Mutex::new(Shared { next: 0, write_at: 0, done: BTreeMap::new() });
    let ready  = Condvar::new();

    thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| loop {
                // Claim the next file, waiting while we are too far ahead
                // of the writer.
                let idx = {
                    let mut g = shared.lock().unwrap();
                    loop {
                        if g.next >= files.len() { return; }
                        if g.next < g.write_at + max_inflight { break; }
                        g = ready.wait(g).unwrap();
                    }
                    let idx = g.next;
                    g.next += 1;
                    idx
                };

                let outcome = convert_file(&files[idx], args, prober, None);

                shared.lock().unwrap().done.insert(idx, outcome);
                ready.notify_all();
            });
        }

        let mut global_base = 0usize;
        let mut shown       = 0usize;
        let mut last_render = 0usize;

        for want in 0..files.len() {
            let outcome = {
                let mut g = shared.lock().unwrap();
                let outcome = loop {
                    if let Some(o) = g.done.remove(&want) { break o; }
                    g = ready.wait(g).unwrap();
                };
                // Let any worker parked on the in-flight cap move on.
                g.write_at = want + 1;
                ready.notify_all();
                outcome
            };

            apply_outcome(outcome, args, &mut global_base, &mut shown,
                          stats, writer, prog, &mut last_render);
        }
    });
}

// ── main ──────────────────────────────────────────────────────────────────────

fn main() {
    const _: () = assert!(RECORD_SIZE == 8356,
        "RECORD_SIZE must be 8356 — update offsets to match V6TrainingData");

    let args      = parse_args();
    let mut stats = Stats::default();

    // ── Syzygy prober ─────────────────────────────────────────────────────────
    let prober = if let Some(ref sz_path) = args.syzygy_path {
        match SyzygyProber::load(sz_path, !args.no_mmap) {
            Ok(p) => {
                eprintln!("♟  Syzygy: tables loaded from {}", sz_path.display());
                if args.no_mmap {
                    eprintln!("♟  Syzygy: --no-mmap — read syscalls (much slower, especially on network/VM/USB filesystems)");
                } else {
                    eprintln!("♟  Syzygy: memory-mapped table reads");
                }
                let inv: TableInventory = p.inventory();
                if inv.file_count > 0 {
                    eprintln!(
                        "♟  Syzygy: found {} table files (up to {}-men)",
                        inv.file_count, inv.max_pieces
                    );
                } else {
                    eprintln!("♟  Syzygy: warning — 0 table files found under the given path(s)");
                }
                match args.backprop_mode {
                    BackpropMode::Off => {
                        eprintln!("♟  Syzygy: forward propagation only (use --backpropagate or --backpropagate-limit N to also patch earlier plies)");
                    }
                    BackpropMode::Unlimited => {
                        eprintln!("♟  Syzygy: backward propagation enabled (unlimited, back to move 1)");
                    }
                    BackpropMode::Limited(n) => {
                        eprintln!("♟  Syzygy: backward propagation enabled (limited to {n} plies before each hit)");
                    }
                }
                p
            }
            Err(e) => {
                eprintln!("❌ {e}");
                process::exit(1);
            }
        }
    } else {
        SyzygyProber::disabled()
    };

    // ── Binpack writer ────────────────────────────────────────────────────────
    let mut writer: Option<BinpackWriter> = if let Some(ref out_path) = args.output {
        match BinpackWriter::create(out_path) {
            Ok(w)  => {
                eprintln!("💾 Output: {}", out_path.display());
                Some(w)
            }
            Err(e) => { eprintln!("❌ Failed to create output file: {e}"); process::exit(1); }
        }
    } else {
        None
    };

    let mut prog: Option<Progress> = if args.verbosity.is_none() {
        Some(Progress::new())
    } else {
        None
    };

    if args.use_parallel() {
        eprintln!("🧵 Converting with {} worker threads", args.jobs.min(args.files.len()));
        run_parallel(&args, &mut stats, &mut writer, &prober, &mut prog);
    } else {
        run_serial(&args, &mut stats, &mut writer, &prober, &mut prog);
    }

    if let Some(w) = writer.as_mut() {
        w.flush();
        let tb_hits             = w.tb_hits();
        let positions_corrected = w.positions_corrected();
        let wdl_orig             = w.wdl_original;
        let wdl_corr             = w.wdl_corrected;

        if let Some(p) = prog.as_ref() {
            p.finish(w.written(), stats.skipped_frc, w.skipped());
        } else {
            eprintln!("💾 Binpack: {} written, {} skipped", w.written(), w.skipped());
        }

        eprintln!(
            "📊 Original  WDL  — wins: {:>8}  draws: {:>8}  losses: {:>8}",
            wdl_orig.wins, wdl_orig.draws, wdl_orig.losses
        );

        if prober.is_loaded() {
            eprintln!("♟  Syzygy: {tb_hits} games had a TB hit");
            eprintln!("♟  Syzygy: {positions_corrected} positions corrected by propagation");
            eprintln!(
                "📊 Corrected WDL  — wins: {:>8}  draws: {:>8}  losses: {:>8}",
                wdl_corr.wins, wdl_corr.draws, wdl_corr.losses
            );
        }
    } else if let Some(p) = prog.as_ref() {
        p.finish(0, stats.skipped_frc, 0);
    }

    if args.summary { stats.print(); }
}