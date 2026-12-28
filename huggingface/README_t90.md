---
license: odbl
pretty_name: Lc0 test90 binpacks (raw)
tags:
  - chess
  - nnue
  - lc0
  - leela-chess-zero
  - stockfish
  - binpack
  - syzygy
---

# ♟️ Lc0 test90 binpacks (raw)

[Leela Chess Zero](https://lczero.org/) **test90** self-play training data, converted to
Stockfish `.binpack` format for NNUE training, with game results corrected using Syzygy
endgame tablebases.

| | |
|---|---|
| **Files** | 1,066 `.binpack` files, one per source tarball |
| **Size** | 45.9 GB |
| **Range** | `20250922-1817` to `20251106-0917` |
| **Source** | https://data.lczero.org/files/training_data/test90/ |
| **Converter** | https://github.com/jshriver/lc0v6-binpack-converter |

Each file keeps the name of its tarball: `training-run3-test90-20250922-1817.tar` became
`training-run3-test90-20250922-1817.binpack`. The range holds 1,073 tarballs. Seven of them
are empty, so they have no binpack.

"Raw" means the positions have not been filtered, shuffled or deduplicated.

## What is in each position

| Field | Where it comes from |
|---|---|
| Position | Rebuilt from the Lc0 V6 record, including castling rights and en passant |
| Move | The best move found by Lc0's search |
| Score | Lc0's `best_q`, converted to centipawns. Proven mates are ±32000 |
| Result | The game result, corrected by Syzygy where a tablebase position was reached |

Only standard chess is included. Chess960/FRC positions, and records whose move is not legal
in standard chess, are skipped.

## Syzygy correction

Each game is probed until its first tablebase hit. That win, draw or loss then replaces the
recorded result for the **whole game**, both forward to the end and back to move 1
(the converter's `--backpropagate` option).

Things to know before training on it:

- **Results before the hit are an assumption.** From the hit onward the result is the
  tablebase value. Earlier positions get the same outcome, even if the true evaluation
  changed hands along the way.
- **The 50-move rule is ignored.** Cursed wins count as wins, and blessed losses as losses.
- **Only results change.** Scores and moves are Lc0's own.
- **Games that never reach a covered position** keep their original Lc0 result.

### Tablebases used

WDL tables (`.rtbw`) only: all 510 tables with 3 to 6 pieces, plus the 30 seven-piece tables
below. They are in two public Kaggle datasets:

- [jshriver/syzygy](https://www.kaggle.com/datasets/jshriver/syzygy): 3-4-5-6-man and 10 seven-man tables
- [jshriver/syzygy7p](https://www.kaggle.com/datasets/jshriver/syzygy7p): 20 more seven-man tables

#### Seven-man tables in `syzygy` (10)

| 4 vs 3 pieces | 5 vs 2 pieces |
|---|---|
| `KBPPvKBP.rtbw` | `KBPPPvKB.rtbw` |
| `KBPPvKPP.rtbw` | `KRPPPvKR.rtbw` |
| `KNPPvKPP.rtbw` |  |
| `KPPPvKBP.rtbw` |  |
| `KPPPvKPP.rtbw` |  |
| `KQPPvKQP.rtbw` |  |
| `KRPPvKPP.rtbw` |  |
| `KRPPvKRP.rtbw` |  |

#### Seven-man tables in `syzygy7p` (20)

| 4 vs 3 pieces | 5 vs 2 pieces |
|---|---|
| `KBPPvKNP.rtbw` | `KBPPPvKN.rtbw` |
| `KBPPvKRP.rtbw` | `KBPPPvKP.rtbw` |
| `KNPPvKBP.rtbw` | `KNPPPvKB.rtbw` |
| `KNPPvKNP.rtbw` | `KNPPPvKN.rtbw` |
| `KNPPvKRP.rtbw` | `KNPPPvKP.rtbw` |
| `KPPPvKNP.rtbw` | `KPPPPvKB.rtbw` |
| `KPPPvKQP.rtbw` | `KPPPPvKN.rtbw` |
| `KPPPvKRP.rtbw` | `KPPPPvKP.rtbw` |
| `KRPPvKBP.rtbw` | `KPPPPvKR.rtbw` |
| `KRPPvKNP.rtbw` | `KQPPPvKQ.rtbw` |

## Reproducing it

The conversion ran on Kaggle, using these files from the converter's repo:

- [fetch_and_convert_t90.py](https://github.com/jshriver/lc0v6-binpack-converter/blob/main/fetch_and_convert_t90.py) downloads, converts and uploads
- [kaggle/convert_cell_t90.txt](https://github.com/jshriver/lc0v6-binpack-converter/blob/main/kaggle/convert_cell_t90.txt) is the notebook cell

## License and credits

Released under the [Open Database License (ODbL)](https://opendatacommons.org/licenses/odbl/).
Thanks to the Leela Chess Zero project and its contributors for the training data, to
Ronald de Man and Bojun Guo for the Syzygy tablebases, and to
[Lichess](https://tablebase.lichess.ovh/) for hosting them.
