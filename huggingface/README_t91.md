---
license: odbl
pretty_name: Lc0 test91 binpacks (raw)
tags:
  - chess
  - nnue
  - lc0
  - leela-chess-zero
  - stockfish
  - binpack
  - syzygy
---

# ♟️ Lc0 test91 binpacks (raw)

[Leela Chess Zero](https://lczero.org/) **test91** self-play training data, converted to
Stockfish `.binpack` format for NNUE training, with game results corrected using Syzygy
endgame tablebases.

| | |
|---|---|
| **Status** | 🚧 In progress: new files are still being added |
| **Files** | One `.binpack` per source tarball, 8,108 when complete |
| **Range** | `20251220-0017` to `20261228-0117` |
| **Source** | https://storage.lczero.org/files/training_data/test91/ |
| **Converter** | https://github.com/jshriver/lc0v6-binpack-converter |

Each file keeps the name of its tarball: `training-run2-test91-20251220-0017.tar` became
`training-run2-test91-20251220-0017.binpack`. The range holds 8,353 tarballs. 245 of them
are empty, so they have no binpack.

## What is in each position

| Field | Where it comes from |
|---|---|
| Position | Rebuilt from the Lc0 V6 record, including castling rights and en passant |
| Move | The best move found by Lc0's search |
| Score | Lc0's `best_q`, converted to centipawns. Proven mates are ±32000 |
| Result | The game result, corrected by Syzygy where a tablebase position was reached |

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

- [fetch_and_convert_t91.py](https://github.com/jshriver/lc0v6-binpack-converter/blob/main/fetch_and_convert_t91.py) downloads, converts and uploads
- [kaggle/convert_cell_t91.txt](https://github.com/jshriver/lc0v6-binpack-converter/blob/main/kaggle/convert_cell_t91.txt) is the notebook cell

## License and credits

Released under the [Open Database License (ODbL)](https://opendatacommons.org/licenses/odbl/).
Thanks to the Leela Chess Zero project and its contributors for the training data, to
Ronald de Man and Bojun Guo for the Syzygy tablebases, and to
[Lichess](https://tablebase.lichess.ovh/) for hosting them.
