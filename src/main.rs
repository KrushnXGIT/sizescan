//! sizescan: what takes the space under a folder, scanned on several threads.
//!
//! Usage: sizescan [PATH] [-j THREADS] [-n TOP]
//!
//! Lists the entries directly inside PATH by total size, biggest first, then the
//! biggest files anywhere below it. It only reads: nothing is deleted.
//!
//! Folders go on one shared stack. Each thread takes a folder, reads it, adds its
//! files to the totals and puts its subfolders back on the stack, so a thread that
//! finishes a small folder picks up work from a big one.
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
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use std::{env, process, thread};

const USAGE: &str = "\
Usage: sizescan [PATH] [-j THREADS] [-n TOP]

Lists what takes the space under PATH (default: the current folder), biggest
first: the entries directly inside it, then the biggest files below it.

  -j, --threads N   threads to scan with (default: one per CPU core)
  -n, --top N       how many entries and files to list (default 20, 0 = all)
  -h, --help        show this help
";

struct Options {
    root: PathBuf,
    threads: usize,
    top: usize,
}

/// One entry directly inside the root; everything below it adds to its totals.
struct Entry {
    name: String,
    is_dir: bool,
    bytes: AtomicU64,
    files: AtomicU64,
}

/// Folders waiting to be read, and how many are waiting or being read.
struct Queue {
    folders: Vec<(PathBuf, usize)>,
    pending: usize,
}

struct Scan {
    queue: Mutex<Queue>,
    wake: Condvar,
    entries: Vec<Entry>,
    files: AtomicU64,
    folders: AtomicU64,
    bytes: AtomicU64,
    unreadable: AtomicU64,
    /// The first few paths that could not be read, to show as examples.
    unreadable_examples: Mutex<Vec<PathBuf>>,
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
        queue: Mutex::new(Queue {
            pending: folders.len(),
            folders,
        }),
        wake: Condvar::new(),
        entries,
        files: AtomicU64::new(0),
        folders: AtomicU64::new(1),
        bytes: AtomicU64::new(0),
        unreadable: AtomicU64::new(0),
        unreadable_examples: Mutex::new(Vec::new()),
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
    let show_progress = io::stderr().is_terminal();
    let found: Vec<Biggest> = thread::scope(|s| {
        let scan = &scan;
        let ticker = show_progress.then(|| s.spawn(move || progress(scan, stopped, started)));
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

/// Takes folders off the stack until every folder has been read.
fn work(scan: &Scan, top: usize) -> Biggest {
    let mut biggest = Biggest::new();
    loop {
        let (folder, group) = {
            let mut queue = scan.queue.lock().unwrap();
            loop {
                if let Some(job) = queue.folders.pop() {
                    break job;
                }
                if queue.pending == 0 {
                    return biggest;
                }
                queue = scan.wake.wait(queue).unwrap();
            }
        };

        let subfolders = scan.read_folder(&folder, group, &mut biggest, top);

        let mut queue = scan.queue.lock().unwrap();
        let added = subfolders.len();
        queue.pending += added;
        queue.pending -= 1;
        queue.folders.extend(subfolders);
        let finished = queue.pending == 0;
        drop(queue);
        // Wake the threads waiting for work, or let them all see that there is none left.
        if finished || added > 1 {
            scan.wake.notify_all();
        } else if added == 1 {
            scan.wake.notify_one();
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
fn progress(scan: &Scan, stopped: Receiver<()>, started: Instant) {
    let mut width = 0;
    while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_millis(150)) {
        let line = format!(
            "scanned {} files in {} folders, {}, {:.1} s",
            commas(scan.files.load(Relaxed)),
            commas(scan.folders.load(Relaxed)),
            human(scan.bytes.load(Relaxed)),
            started.elapsed().as_secs_f64()
        );
        width = width.max(line.len());
        eprint!("\r{line:width$}");
        let _ = io::stderr().flush();
    }
    eprint!("\r{:width$}\r", "");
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
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                print!("{USAGE}");
                process::exit(0);
            }
            Some("-j" | "--threads") => threads = number(args.next(), "--threads")?,
            Some("-n" | "--top") => top = number(args.next(), "--top")?,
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
