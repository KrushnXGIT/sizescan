# sizescan

**Find what consumes your disk space.**

`sizescan` is a fast, multithreaded command-line disk usage analyzer written in Rust. It scans directory trees, ranks the largest entries, and identifies the biggest files without following symbolic links.

Designed to be fast, predictable, and lightweight.

---

## Overview

- **Parallel traversal** — dynamically shared directory work across multiple threads
- **Largest entries** — rank directories and files directly inside the target path
- **Largest files** — identify the biggest files anywhere in the scanned tree
- **Live progress** — monitor files, directories, bytes, and elapsed time
- **Exact progress bar** — with `-p`, measure the tree first on all threads, then scan against a known total
- **Bounded results** — maintain top-N results without sorting every file
- **No link traversal** — symbolic links and junctions are skipped
- **Read-only** — scanning never modifies or deletes files

## Install
```sh
cargo install sizescan
```
OR
With Rust 1.87 or newer:

```sh
cargo install --git https://github.com/KrushnXGIT/sizescan --tag v0.2.0
```

On Windows you can also download `sizescan.exe` from the [latest release](https://github.com/KrushnXGIT/sizescan/releases/latest).

## Usage

```sh
sizescan [PATH] [-j THREADS] [-n TOP] [-p]
```

Scan the current directory:

```sh
sizescan
```

Scan a specific directory:

```sh
sizescan ~/Downloads
```

Specify the worker count:

```sh
sizescan /path/to/directory -j 8
```

Limit output:

```sh
sizescan /path/to/directory -n 10
```

Display all results:

```sh
sizescan /path/to/directory -n 0
```

Show an exact progress bar (the tree is measured first, then scanned):

```sh
sizescan /path/to/directory -p
```

## Options

| Option | Description | Default |
|---|---|---|
| `PATH` | Directory to scan | Current directory |
| `-j`, `--threads` | Number of worker threads | CPU count |
| `-n`, `--top` | Maximum entries and files displayed | `20` |
| `-p`, `--progress` | Measure the tree first, then scan with an exact progress bar | Off |
| `-h`, `--help` | Display help | — |

## Output

SizeScan reports:

- **Total usage** — aggregate file lengths encountered during the scan
- **Largest entries** — immediate children of the target directory, ranked by size
- **Largest files** — files ranked globally across the scanned tree
- **Scan statistics** — files, directories, elapsed time, and worker count
- **Unreadable paths** — inaccessible locations with example paths

Sizes are displayed using 1024-based units.

## Architecture

SizeScan uses a shared directory work queue.

The root directory is enumerated first, establishing each immediate entry as a size-accounting group. Worker threads then consume directory tasks, scan their contents, accumulate file sizes into the corresponding group, and enqueue discovered subdirectories.

Each worker maintains a local top-N heap for the largest files. Local results are merged after scanning, avoiding shared contention for the global file-ranking structure.

```text
                  ┌──────────────┐
                  │  Root Scan   │
                  └──────┬───────┘
                         │
                ┌────────▼─────────┐
                │ Shared Work Queue│
                └────────┬─────────┘
                         │
           ┌─────────────┼─────────────┐
           ▼             ▼             ▼
       Worker 1      Worker 2      Worker N
           │             │             │
           └─────────────┼─────────────┘
                         │
                ┌────────▼────────┐
                │  Local Top-N    │
                │     Heaps       │
                └────────┬────────┘
                         │
                ┌────────▼────────┐
                │  Merge Results  │
                └─────────────────┘
```

## Semantics

SizeScan measures file lengths, not allocated disk blocks.

- Hard links are counted once per directory entry.
- Cloud placeholders are counted using their reported file length.
- Symbolic links and junctions are not followed.
- Inaccessible paths are reported and excluded from totals.
- Results may reflect filesystem changes occurring during a scan.

## Build

Requires Rust 1.87 or newer.

```sh
git clone https://github.com/KrushnXGIT/sizescan.git
cd sizescan
cargo build --release
```

Run the release binary:

```sh
./target/release/sizescan [PATH]
```

## Contributing

Contributions, bug reports, and ideas are welcome.

See [`CONTRIBUTING.md`](CONTRIBUTING.md) for development guidelines.

## License

Licensed under the Apache License, Version 2.0.
See [`LICENSE`](LICENSE) for details.
