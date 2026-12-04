//! sizescan: what takes the space under a folder, scanned on several threads.
//!
//! Usage: sizescan [PATH] [-j THREADS] [-n TOP] [-p]
//!
//! Lists the entries directly inside PATH by total size, biggest first, then the
//! biggest files anywhere below it. It only reads: nothing is deleted.
//!
//! Folders go on one shared stack. Each thread takes a folder, reads it, adds its
//! files to the totals and puts its subfolders back on the stack, so a thread that
//! finishes a small folder picks up work from a big one.
//!
//! With -p, the tree is measured first and scanned second, both on several threads,
//! so the progress bar has an exact total to measure against: the bytes of every
//! file on Windows, where lengths come with the folder listing, and files plus
//! folders elsewhere.
//!
//! Sizes are file lengths: a hard link counts once per link, and a cloud
//! placeholder (an "online-only" OneDrive file) counts its full length.
//! Symbolic links and junctions are not followed.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ffi::OsString;
use std::fs::{self, DirEntry};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{self, Relaxed},
};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use std::{env, process, thread};

const USAGE: &str = "\
Usage: sizescan [PATH] [-j THREADS] [-n TOP] [-p]

Lists what takes the space under PATH (default: the current folder), biggest
first: the entries directly inside it, then the biggest files below it.

  -j, --threads N   threads to scan with (default: one per CPU core)
  -n, --top N       how many entries and files to list (default 20, 0 = all)
  -p, --progress    measure the tree first, then scan with an exact progress bar
  -h, --help        show this help
";

/// Width of the progress bar, in characters. Small enough that a whole progress
/// line fits in an 80-column terminal: a longer line wraps, and `\r` can then no
/// longer go back to its start, so old lines would pile up.
const BAR_WIDTH: usize = 20;

/// What the progress bar measures. On Windows the folder listing carries each
/// file's length, so adding up bytes is nearly free. Elsewhere a length costs one
/// call per file, so the counting pass only counts files and folders, which is
/// much quicker.
const COUNT_BYTES: bool = cfg!(windows);

struct Options {
    root: PathBuf,
    threads: usize,
    top: usize,
    progress: bool,
}

/// One entry directly inside the root; everything below it adds to its totals.
struct Entry {
    name: String,
    is_dir: bool,
    bytes: AtomicU64,
    files: AtomicU64,
}

/// Folders shared by the threads that read them. Used by the scan, and by the
/// counting pass of -p.
struct Stack<T> {
    queue: Mutex<Queue<T>>,
    wake: Condvar,
}

/// Folders waiting to be read, and how many are waiting or being read.
struct Queue<T> {
    folders: Vec<T>,
    pending: usize,
}

struct Scan {
    stack: Stack<(PathBuf, usize)>,
    entries: Vec<Entry>,
    files: AtomicU64,
    folders: AtomicU64,
    bytes: AtomicU64,
    unreadable: AtomicU64,
    /// The first few paths that could not be read, to show as examples.
    unreadable_examples: Mutex<Vec<PathBuf>>,
    /// Work found so far by the counting pass (only with -p): bytes if
    /// `COUNT_BYTES`, otherwise files plus folders.
    total: AtomicU64,
    /// Set when the counting pass has walked the whole tree.
    counted: AtomicBool,
}

/// The biggest files seen so far, smallest on top so it is the one dropped.
type Biggest = BinaryHeap<Reverse<(u64, PathBuf)>>;

fn main() {
    let opts = parse_args().unwrap_or_else(|e| fail(&e));
    let meta =
        fs::metadata(&opts.root).unwrap_or_else(|e| fail(&format!("{}: {e}", opts.root.display())));
    if !meta.is_dir() {
        println!("{}  {}", human(meta.len()), opts.root.display());
        return;
    }
    let root = std::path::absolute(&opts.root).unwrap_or_else(|_| opts.root.clone());
    let started = Instant::now();

    // Read the root on this thread: each of its entries gets its own totals.
    let listing = fs::read_dir(&root).unwrap_or_else(|e| fail(&format!("{}: {e}", root.display())));
    let mut entries = Vec::new();
    let mut folders = Vec::new();
    let mut root_files = Vec::new();
    let mut unreadable = Vec::new();
    for item in listing {
        let Ok(item) = item else {
            unreadable.push(root.clone());
            continue;
        };
        let Ok(kind) = item.file_type() else {
            unreadable.push(item.path());
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let group = entries.len();
        entries.push(Entry {
            name: item.file_name().to_string_lossy().into_owned(),
            is_dir: kind.is_dir(),
            bytes: AtomicU64::new(0),
            files: AtomicU64::new(0),
        });
        if kind.is_dir() {
            folders.push((item.path(), group));
        } else {
            root_files.push((item, group));
        }
    }

    let scan = Scan {
        stack: Stack::new(folders),
        entries,
        files: AtomicU64::new(0),
        folders: AtomicU64::new(1),
        bytes: AtomicU64::new(0),
        unreadable: AtomicU64::new(0),
        unreadable_examples: Mutex::new(Vec::new()),
        total: AtomicU64::new(0),
        counted: AtomicBool::new(false),
    };
    for path in &unreadable {
        scan.cannot_read(path);
    }
    let mut biggest = Biggest::new();
    for (item, group) in &root_files {
        scan.add_file(item, *group, &mut biggest, opts.top);
    }

    // Dropping `stop` tells the progress line to clear itself right away.
    let (stop, stopped) = mpsc::channel::<()>();
    // -p is an explicit ask, so it draws even where the terminal is not detected:
    // the older terminals of Git Bash can fool the check. Without -p the plain
    // progress line still shows only on a terminal.
    let show_progress = opts.progress || io::stderr().is_terminal();
    let bar_on = opts.progress;
    let found: Vec<Biggest> = thread::scope(|s| {
        let scan = &scan;
        let root = &root;
        let ticker =
            show_progress.then(|| s.spawn(move || progress(scan, stopped, started, bar_on)));
        // With -p the whole tree is measured first, while the ticker shows that
        // something is happening. The scan starts once the total is known.
        if bar_on {
            count_total(scan, root, opts.threads);
        }
        let workers: Vec<_> = (0..opts.threads)
            .map(|_| s.spawn(move || work(scan, opts.top)))
            .collect();
        let found = workers.into_iter().map(|w| w.join().unwrap()).collect();
        drop(stop);
        if let Some(ticker) = ticker {
            ticker.join().unwrap();
        }
        found
    });
    let took = started.elapsed();

    for heap in found {
        biggest.extend(heap);
    }
    report(&scan, &root, biggest, &opts, took);
}

/// Reads folders off the stack until every folder has been read.
fn work(scan: &Scan, top: usize) -> Biggest {
    let mut biggest = Biggest::new();
    scan.stack
        .drain(|(folder, group)| scan.read_folder(&folder, group, &mut biggest, top));
    biggest
}

impl<T> Stack<T> {
    fn new(folders: Vec<T>) -> Self {
        Stack {
            queue: Mutex::new(Queue {
                pending: folders.len(),
                folders,
            }),
            wake: Condvar::new(),
        }
    }

    /// Takes folders off the stack until every folder has been read. `read` reads
    /// one and returns its subfolders, which go back on the stack.
    fn drain(&self, mut read: impl FnMut(T) -> Vec<T>) {
        loop {
            let folder = {
                let mut queue = self.queue.lock().unwrap();
                loop {
                    if let Some(folder) = queue.folders.pop() {
                        break folder;
                    }
                    if queue.pending == 0 {
                        return;
                    }
                    queue = self.wake.wait(queue).unwrap();
                }
            };

            let subfolders = read(folder);

            let mut queue = self.queue.lock().unwrap();
            let added = subfolders.len();
            queue.pending += added;
            queue.pending -= 1;
            queue.folders.extend(subfolders);
            let finished = queue.pending == 0;
            drop(queue);
            // Wake the threads waiting for work, or let them all see that there is none left.
            if finished || added > 1 {
                self.wake.notify_all();
            } else if added == 1 {
                self.wake.notify_one();
            }
        }
    }
}

impl Scan {
    /// Counts the files in a folder and returns its subfolders.
    fn read_folder(
        &self,
        folder: &Path,
        group: usize,
        biggest: &mut Biggest,
        top: usize,
    ) -> Vec<(PathBuf, usize)> {
        let mut subfolders = Vec::new();
        let Ok(listing) = fs::read_dir(folder) else {
            self.cannot_read(folder);
            return subfolders;
        };
        self.folders.fetch_add(1, Relaxed);
        for item in listing {
            let Ok(item) = item else {
                self.cannot_read(folder);
                continue;
            };
            match item.file_type() {
                Ok(kind) if kind.is_symlink() => {}
                Ok(kind) if kind.is_dir() => subfolders.push((item.path(), group)),
                Ok(_) => self.add_file(&item, group, biggest, top),
                Err(_) => self.cannot_read(&item.path()),
            }
        }
        subfolders
    }

    fn add_file(&self, item: &DirEntry, group: usize, biggest: &mut Biggest, top: usize) {
        // On Windows the length comes with the folder listing, so this costs no extra call.
        let len = match item.metadata() {
            Ok(meta) => meta.len(),
            Err(_) => return self.cannot_read(&item.path()),
        };
        let entry = &self.entries[group];
        entry.bytes.fetch_add(len, Relaxed);
        entry.files.fetch_add(1, Relaxed);
        self.files.fetch_add(1, Relaxed);
        self.bytes.fetch_add(len, Relaxed);

        // Build the path only for a file that makes the list.
        let smallest_kept = biggest.peek().map_or(0, |Reverse((size, _))| *size);
        if top == 0 || biggest.len() < top || len > smallest_kept {
            biggest.push(Reverse((len, item.path())));
            if top > 0 && biggest.len() > top {
                biggest.pop();
            }
        }
    }

    fn cannot_read(&self, path: &Path) {
        if self.unreadable.fetch_add(1, Relaxed) < 3 {
            self.unreadable_examples
                .lock()
                .unwrap()
                .push(path.to_path_buf());
        }
    }
}

/// Rewrites one line on stderr with the running totals until the scan is done.
///
/// With `with_bar` (-p) the line starts with a bar. The whole tree is measured
/// before the scan starts (`count_total`): while that runs a block slides along
/// the bar and the line says how much has been found so far. Once the total is
/// known the bar fills as the scan does the work, so it is exact.
fn progress(scan: &Scan, stopped: Receiver<()>, started: Instant, with_bar: bool) {
    let mut width = 0;
    let mut tick = 0;
    while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_millis(150)) {
        tick += 1;
        let seconds = started.elapsed().as_secs_f64();
        let line = if !with_bar {
            scan_line(
                scan.files.load(Relaxed),
                scan.folders.load(Relaxed),
                scan.bytes.load(Relaxed),
                seconds,
            )
        } else if !scan.counted.load(Ordering::Acquire) {
            counting_line(tick, scan.total.load(Relaxed), seconds)
        } else {
            let done = if COUNT_BYTES {
                scan.bytes.load(Relaxed)
            } else {
                scan.files.load(Relaxed) + scan.folders.load(Relaxed)
            };
            bar_line(done, scan.total.load(Relaxed), seconds)
        };
        // Pad with what the screen shows, not the color codes, so a shorter
        // line fully covers a longer one.
        let shown = visible_len(&line);
        width = width.max(shown);
        eprint!("\r{line}{}", " ".repeat(width - shown));
        let _ = io::stderr().flush();
    }
    eprint!("\r{:width$}\r", "");
}

/// The progress line without -p.
fn scan_line(files: u64, folders: u64, bytes: u64, seconds: f64) -> String {
    format!(
        "scanned {} files in {} folders, {}, {seconds:.1} s",
        commas(files),
        commas(folders),
        human(bytes),
    )
}

/// The -p line while the tree is still being measured.
fn counting_line(tick: usize, found: u64, seconds: f64) -> String {
    let found = if COUNT_BYTES {
        human(found)
    } else {
        count(found, "item")
    };
    format!(
        "{}  counting... {found} found, {seconds:.1} s",
        marquee(tick)
    )
}

/// The -p line once the total is known: the bar, how far along it is, and the
/// time. The file and folder counts wait for the report, to keep it short.
fn bar_line(done: u64, total: u64, seconds: f64) -> String {
    let share = if total == 0 {
        1.0 // a tree with nothing in it is already done
    } else {
        (done as f64 / total as f64).min(1.0)
    };
    let (done, total) = if COUNT_BYTES {
        (human(done), human(total))
    } else {
        (commas(done), count(total, "item"))
    };
    format!(
        "{}  {:>3}%  {done} of {total}, {seconds:.1} s",
        bar(share),
        (share * 100.0) as u32
    )
}

/// How many characters a line takes on screen: its color codes take none.
fn visible_len(line: &str) -> usize {
    let mut shown = 0;
    let mut in_code = false;
    for c in line.chars() {
        match c {
            '\x1b' => in_code = true,
            'm' if in_code => in_code = false,
            _ if in_code => {}
            _ => shown += 1,
        }
    }
    shown
}

/// With -p, runs before the scan starts: walks the whole tree on `threads` threads,
/// sharing folders the way the scan does, and adds up what the scan is going to
/// do, so the bar knows the real total. That is the length of every file (much
/// like `du`, or uutils' `cp --progress`) when `COUNT_BYTES`, otherwise one per
/// file and folder. The ticker reads `total` while it grows.
fn count_total(scan: &Scan, root: &Path, threads: usize) {
    let stack = Stack::new(vec![root.to_path_buf()]);
    thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| stack.drain(|folder| count_folder(scan, &folder)));
        }
    });
    scan.counted.store(true, Ordering::Release);
}

/// Adds what one folder holds to `scan.total` and returns its subfolders.
fn count_folder(scan: &Scan, folder: &Path) -> Vec<PathBuf> {
    let mut subfolders = Vec::new();
    let Ok(listing) = fs::read_dir(folder) else {
        return subfolders;
    };
    // A folder counts as one item, but adds no bytes.
    let mut found = if COUNT_BYTES { 0 } else { 1 };
    for item in listing.flatten() {
        match item.file_type() {
            Ok(kind) if kind.is_symlink() => {}
            Ok(kind) if kind.is_dir() => subfolders.push(item.path()),
            // A file whose length cannot be read is not counted by the scan either.
            Ok(_) if COUNT_BYTES => found += item.metadata().map_or(0, |meta| meta.len()),
            Ok(_) => found += 1,
            Err(_) => {}
        }
    }
    scan.total.fetch_add(found, Relaxed);
    subfolders
}

/// The bar while the total is still unknown: a white block bouncing along the
/// gray track, one step per call.
fn marquee(tick: usize) -> String {
    const BLOCK: usize = 6;
    let span = BAR_WIDTH - BLOCK;
    let step = tick % (2 * span);
    let pos = if step <= span { step } else { 2 * span - step };
    format!(
        "\x1b[100m{}\x1b[107m{}\x1b[100m{}\x1b[0m",
        " ".repeat(pos),
        " ".repeat(BLOCK),
        " ".repeat(span - pos)
    )
}

/// A plain bar: the done part is solid white, the rest a dim gray track.
/// Drawn as colored spaces (ANSI background colors), so it needs a terminal
/// that understands them, such as Windows Terminal.
fn bar(fraction: f64) -> String {
    let filled = ((fraction * BAR_WIDTH as f64) as usize).min(BAR_WIDTH);
    format!(
        "\x1b[107m{}\x1b[100m{}\x1b[0m",
        " ".repeat(filled),
        " ".repeat(BAR_WIDTH - filled)
    )
}

fn report(scan: &Scan, root: &Path, biggest: Biggest, opts: &Options, took: Duration) {
    let total = scan.bytes.load(Relaxed);
    let limit = if opts.top == 0 { usize::MAX } else { opts.top };
    println!(
        "{}: {} in {} and {}, scanned in {:.2} s on {}",
        root.display(),
        human(total),
        count(scan.files.load(Relaxed), "file"),
        count(scan.folders.load(Relaxed), "folder"),
        took.as_secs_f64(),
        count(opts.threads as u64, "thread")
    );

    let mut entries: Vec<&Entry> = scan.entries.iter().collect();
    entries.sort_by_key(|e| Reverse(e.bytes.load(Relaxed)));
    println!("\nBiggest entries in it:");
    for e in entries.iter().take(limit) {
        let bytes = e.bytes.load(Relaxed);
        let share = if total == 0 {
            0.0
        } else {
            bytes as f64 * 100.0 / total as f64
        };
        let files = e.files.load(Relaxed);
        if e.is_dir {
            println!(
                "{:>10} {share:>5.1}%  {}{}  ({})",
                human(bytes),
                e.name,
                std::path::MAIN_SEPARATOR,
                count(files, "file")
            );
        } else {
            println!("{:>10} {share:>5.1}%  {}", human(bytes), e.name);
        }
    }
    if entries.len() > limit {
        let rest: u64 = entries[limit..].iter().map(|e| e.bytes.load(Relaxed)).sum();
        println!(
            "{:>10}         ...plus {}",
            human(rest),
            count((entries.len() - limit) as u64, "entry")
        );
    }

    let mut files: Vec<(u64, PathBuf)> = biggest.into_iter().map(|Reverse(f)| f).collect();
    files.sort_by(|a, b| b.cmp(a));
    files.truncate(limit);
    if !files.is_empty() {
        println!("\nBiggest files:");
        for (size, path) in &files {
            let shown = path.strip_prefix(root).unwrap_or(path);
            println!("{:>10}  {}", human(*size), shown.display());
        }
    }

    let unreadable = scan.unreadable.load(Relaxed);
    if unreadable > 0 {
        println!(
            "\n{} could not be read and {} not counted (often access denied; run as admin to include them), e.g.:",
            count(unreadable, "item"),
            if unreadable == 1 { "is" } else { "are" }
        );
        for path in scan.unreadable_examples.lock().unwrap().iter() {
            println!("  {}", path.display());
        }
    }
}

fn parse_args() -> Result<Options, String> {
    let mut root = None;
    let mut threads = thread::available_parallelism().map_or(4, |n| n.get());
    let mut top = 20;
    let mut progress = false;
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                print!("{USAGE}");
                process::exit(0);
            }
            Some("-j" | "--threads") => threads = number(args.next(), "--threads")?,
            Some("-n" | "--top") => top = number(args.next(), "--top")?,
            Some("-p" | "--progress") => progress = true,
            Some(flag) if flag.starts_with('-') && flag.len() > 1 => {
                return Err(format!("unknown option {flag}\n\n{USAGE}"));
            }
            _ if root.is_none() => root = Some(PathBuf::from(arg)),
            _ => return Err(format!("only one path, please\n\n{USAGE}")),
        }
    }
    if threads == 0 {
        return Err("--threads must be at least 1".into());
    }
    Ok(Options {
        root: root.unwrap_or_else(|| PathBuf::from(".")),
        threads,
        top,
        progress,
    })
}

fn number(value: Option<OsString>, flag: &str) -> Result<usize, String> {
    value
        .and_then(|v| v.to_str()?.parse().ok())
        .ok_or(format!("{flag} needs a number"))
}

fn fail(msg: &str) -> ! {
    eprintln!("sizescan: {msg}");
    process::exit(1);
}

/// 1536 -> "1.5 KB" (1024-based, as Windows Explorer shows sizes).
fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// (1, "file") -> "1 file", (1234, "entry") -> "1,234 entries".
fn count(n: u64, word: &str) -> String {
    match (n, word.strip_suffix('y')) {
        (1, _) => format!("1 {word}"),
        (_, Some(stem)) => format!("{} {stem}ies", commas(n)),
        _ => format!("{} {word}s", commas(n)),
    }
}

/// 1234567 -> "1,234,567".
fn commas(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// More than any real tree holds, and a scan of nearly three hours: if the
    /// lines fit with these, they fit.
    const TOTAL: u64 = if COUNT_BYTES { 1 << 50 } else { 10_000_000_000 };
    const SLOW: f64 = 9999.9;

    #[test]
    fn color_codes_take_no_room() {
        assert_eq!(visible_len("\x1b[107mab\x1b[0m"), 2);
        assert_eq!(visible_len(&bar(0.5)), BAR_WIDTH);
        for tick in 0..100 {
            assert_eq!(visible_len(&marquee(tick)), BAR_WIDTH);
        }
    }

    #[test]
    fn progress_lines_fit_in_80_columns() {
        for line in [
            scan_line(10_000_000_000, 10_000_000_000, 1 << 50, SLOW),
            counting_line(7, TOTAL, SLOW),
            bar_line(TOTAL - 1, TOTAL, SLOW),
        ] {
            let shown = visible_len(&line);
            assert!(shown <= 80, "{shown} columns: {line:?}");
        }
    }

    #[test]
    fn bar_line_counts_up_to_100_percent() {
        assert!(bar_line(0, 1000, 0.0).contains("  0%"));
        assert!(bar_line(999, 1000, 0.0).contains(" 99%"));
        assert!(bar_line(1000, 1000, 0.0).contains("100%"));
        // A tree with nothing in it is already done.
        assert!(bar_line(0, 0, 0.0).contains("100%"));
    }
}
