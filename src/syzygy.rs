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
//! Syzygy endgame tablebase probe wrapper.
//!
//! ## Feature flag
//!
//! This module is compiled only when the `syzygy` feature is enabled
//! (the default).  When the feature is absent the public API is replaced
//! by a zero-cost stub so the rest of the codebase compiles unchanged.
//!
//! ## Memory-mapped reads (the reason this is not glacial)
//!
//! `shakmaty_syzygy`'s default `OsFilesystem` issues one `pread` syscall
//! per primitive value it reads out of a table file: `WdlTable::new`
//! walks the Huffman symbol table two bytes at a time, and the
//! sparse-index / block-length scans are much the same. A measured run
//! did 1.4 million read syscalls to move ~1.2 MB — about 9 bytes per
//! syscall. On a local filesystem a `pread` costs ~1 us and nobody
//! notices; across a network or VM filesystem boundary (WSL's 9p/DrvFs
//! mounts, a UNC path, a USB enclosure) every one of them is a round
//! trip and the run takes hundreds of times longer, with neither CPU nor
//! disk bandwidth looking busy because there is only ever one tiny
//! request in flight.
//!
//! So we default to `Tablebase::with_mmap_filesystem()`, which the crate
//! documents as avoiding "the significant syscall overhead of the default
//! implementation". Same 200 games over a 9p-mounted tablebase: >4.5 min
//! with the default reader, 1.9 s with mmap.
//!
//! The constructor is `unsafe` because reads become page faults: a table
//! file modified underneath us, or an I/O error (a tablebase drive that
//! disconnects mid-run), raises `SIGBUS` instead of returning an
//! `io::Error`. `--no-mmap` selects the syscall-based reader for anyone
//! who would rather have the error.
//!
//! ## Piece-count guard
//!
//! We skip the probe entirely for positions with more pieces than the
//! loaded tables actually cover — not a hardcoded 7. The check itself is
//! cheap (`Board::occupied()` is one popcount), but what it guards is
//! not: `probe_wdl_after_zeroing` resolves capture sequences by cloning
//! the position and recursing before it can discover there was never a
//! table to consult. Against a 6-man set, every 7-piece position used to
//! pay for that search and then fail.
//!
//! ## WDL → result
//!
//! `probe_wdl_after_zeroing` ignores the 50-move clock, which is correct
//! for training data: we want the unconditional game-theoretic outcome.
//!
//! `Wdl::signum()` collapses the five WDL values to +1/0/-1, treating
//! CursedWin as a win and BlessedLoss as a loss — the right choice for
//! training signal quality.
//!
//! The returned value is **side-to-move relative**, matching the convention
//! of `TrainingDataEntry::result` in sfbinpack.
//!
//! ## Load-time table inventory
//!
//! `load()` reports how many table files it found and the largest piece
//! count among them (e.g. "found 1742 tables, up to 6-men"). Both numbers
//! come directly from `shakmaty_syzygy::Tablebase`'s own API rather than
//! anything we infer ourselves:
//!
//! - `Tablebase::add_directory()` returns `io::Result<usize>`, where the
//!   `usize` is the count of table files it added from that directory.
//!   Summing this across all configured directories gives `file_count`.
//! - `Tablebase::max_pieces()` returns the largest material count seen
//!   across every table file added so far. It's a plain field on the
//!   struct that's updated via `max(self.max_pieces, pieces)` each time a
//!   file is added, so it's fully data-driven — calling it once after all
//!   directories are loaded gives the true maximum across everything we
//!   loaded, not a hardcoded constant.
//!
//! (Verified against the vendored source for shakmaty-syzygy 0.24.0 and
//! 0.28.1; both versions expose the same signatures.)

// ── Feature-enabled implementation ───────────────────────────────────────────

#[cfg(feature = "syzygy")]
mod inner {
    use std::path::Path;
    use shakmaty::{Chess, Position};
    use shakmaty_syzygy::Tablebase;

    /// Largest piece count for which Syzygy tables exist at all.
    const MAX_PIECES: usize = 7;

    /// Summary of the table files discovered at load time.
    #[derive(Default, Clone, Copy)]
    pub struct TableInventory {
        /// Total number of table files added, summed across all configured
        /// directories (each directory's contribution comes straight from
        /// `Tablebase::add_directory`'s return value).
        pub file_count:   usize,
        /// Largest material count (`max_pieces()`) across every table file
        /// added. `0` if no tables were found (mirrors the crate's own
        /// default of `0` before any file is added).
        pub max_pieces:   usize,
    }

    /// Thin wrapper around a `shakmaty_syzygy::Tablebase<Chess>`.
    ///
    /// Constructed once at startup and shared for the lifetime of the run.
    /// `probe` is the only public entry point; it is designed to be called
    /// on every position until the first hit, after which the caller should
    /// stop probing and propagate the result.
    pub struct SyzygyProber {
        tables:      Tablebase<Chess>,
        loaded:      bool,
        inventory:   TableInventory,
        /// Largest piece count worth probing: the Syzygy ceiling capped by
        /// what the loaded tables actually cover. See the piece-count guard
        /// in the module docs.
        probe_limit: usize,
    }

    /// Build an empty `Tablebase`, memory-mapped unless `mmap` is `false`.
    #[cfg(target_pointer_width = "64")]
    fn new_tables(mmap: bool) -> Tablebase<Chess> {
        if mmap {
            // Safety: table files are read-only data. The contract we pass
            // on to the user is "do not modify or unplug the tablebases
            // while a conversion is running"; `--no-mmap` is the way out
            // for anyone who cannot promise that.
            unsafe { Tablebase::with_mmap_filesystem() }
        } else {
            Tablebase::new()
        }
    }

    /// 32-bit targets cannot map multi-gigabyte tables, so they always get
    /// the syscall-based reader.
    #[cfg(not(target_pointer_width = "64"))]
    fn new_tables(_mmap: bool) -> Tablebase<Chess> {
        Tablebase::new()
    }

    impl SyzygyProber {
        /// Create a prober with no tables loaded.  All probes will return `None`.
        pub fn disabled() -> Self {
            Self {
                tables:      Tablebase::new(),
                loaded:      false,
                inventory:   TableInventory::default(),
                probe_limit: 0,
            }
        }

        /// Load all `.rtbw` / `.rtbz` files found under one or more paths.
        ///
        /// `path` may contain multiple directories separated by `:` (or `;`
        /// on Windows), e.g. `--syzygy-path /tb/3-4-5:/tb/6-piece`.
        /// Each directory is added in order; duplicates are harmless.
        ///
        /// `mmap` selects the memory-mapped reader (see module docs); pass
        /// `false` for the syscall-based one.
        ///
        /// Returns an error string if any directory cannot be read.
        ///
        /// On success, also builds a `TableInventory` from the same calls
        /// used to load the tables: `file_count` is the sum of each
        /// `add_directory()` call's returned file count, and `max_pieces`
        /// is read once via `Tablebase::max_pieces()` after every directory
        /// has been added.
        pub fn load(path: &Path, mmap: bool) -> Result<Self, String> {
            let separator = if cfg!(windows) { ';' } else { ':' };
            let path_str  = path.to_string_lossy();
            let dirs: Vec<&str> = path_str.split(separator).collect();

            let mut tables = new_tables(mmap);
            let mut file_count = 0usize;

            for dir in &dirs {
                let p = std::path::Path::new(dir);
                let added = tables
                    .add_directory(p)
                    .map_err(|e| format!("syzygy: failed to load {}: {e}", p.display()))?;
                file_count += added;
            }

            let inventory = TableInventory {
                file_count,
                max_pieces: tables.max_pieces(),
            };
            let probe_limit = MAX_PIECES.min(inventory.max_pieces);

            Ok(Self { tables, loaded: true, inventory, probe_limit })
        }

        /// Returns `true` if any tables were loaded.
        pub fn is_loaded(&self) -> bool { self.loaded }

        /// Inventory of table files discovered at load time (file count and
        /// the largest material count among them). Zeroed if `load()` was
        /// never called successfully.
        pub fn inventory(&self) -> TableInventory { self.inventory }

        /// Probe the position described by `fen`.
        ///
        /// Returns `Some(result)` where `result` is +1 (STM wins), 0 (draw),
        /// or -1 (STM loses), or `None` if:
        /// - No tables are loaded.
        /// - The position has more pieces than the loaded tables cover.
        /// - The position is not in the tablebase.
        /// - The FEN cannot be parsed as standard chess (should not happen
        ///   since `check_legal_standard_chess` already validated it).
        /// - The probe fails for any other reason.
        pub fn probe(&self, _fen: &str, shakmaty_pos: &Chess) -> Option<i16> {
            if !self.loaded {
                return None;
            }
            // Skip positions no loaded table can cover, before the probe
            // spends a capture search finding that out.
            let piece_count = shakmaty_pos.board().occupied().count();
            if piece_count > self.probe_limit {
                return None;
            }
            match self.tables.probe_wdl_after_zeroing(shakmaty_pos) {
                Ok(wdl) => Some(wdl.signum() as i16),
                Err(_)  => None,
            }
        }
    }
}

// ── Zero-cost stub when feature is disabled ───────────────────────────────────

#[cfg(not(feature = "syzygy"))]
mod inner {
    use std::path::Path;
    use shakmaty::Chess;

    #[derive(Default, Clone, Copy)]
    pub struct TableInventory {
        pub file_count: usize,
        pub max_pieces: usize,
    }

    pub struct SyzygyProber;

    impl SyzygyProber {
        pub fn disabled() -> Self { Self }
        pub fn load(_path: &Path, _mmap: bool) -> Result<Self, String> {
            Err("syzygy feature not compiled in".to_string())
        }
        pub fn is_loaded(&self) -> bool { false }
        pub fn inventory(&self) -> TableInventory { TableInventory::default() }
        pub fn probe(&self, _fen: &str, _pos: &Chess) -> Option<i16> { None }
    }
}

// Re-export so callers just use `syzygy::SyzygyProber` / `syzygy::TableInventory`.
pub use inner::{SyzygyProber, TableInventory};