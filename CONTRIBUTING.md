# Contributing to sizescan

Thanks for wanting to help! This document explains how sizescan is built and
what we expect from a change. Its shape and much of its spirit come from
[uutils/coreutils' contributing guide](https://github.com/uutils/coreutils/blob/main/CONTRIBUTING.md),
adapted to a small, single-binary tool.

## Design goals

- **Read-only.** sizescan never writes, moves or deletes anything it scans. No
  change will be accepted that breaks this, behind a flag or otherwise.
- **Reliable.** A scan should never fail because of what it finds. Unreadable
  folders, odd names and files that vanish mid-scan are counted and reported,
  and the scan carries on.
- **Fast.** Folders are shared between threads through one work stack, so no
  thread sits idle while another has work. Changes should keep it that way.
- **Small.** The binary depends on the standard library only and stays around
  300 KB.
- **Cross-platform.** It must build and behave the same on Windows, Linux and
  macOS.
- **Honest numbers.** What sizescan prints must be what it measured. Its exact
  meaning (file lengths, hard links counted per link, links not followed) is
  written down in the README; keep it true.

## How to help

Writing code is only one way. Reporting issues and improving documentation
matter just as much.

### Reporting issues

We can't fix bugs we don't know about. A good issue:

- Is checked against the latest `main`.
- Isn't already reported. Search the existing issues first.
- Says which sizescan version or commit, which OS, and which file system (NTFS,
  ext4, APFS, a network share, a OneDrive folder...) you ran it on.
- Gives the exact command and its full output, and what you expected instead.
- Can be reproduced. For performance reports, include the rough size of the
  tree (files, folders, bytes), the thread count, and whether the cache was cold
  or warm.

### Writing code

For anything beyond a small fix, **open an issue first** and agree on the
approach. We would rather say "not this way" before you spend an evening on it
than after. The same goes for anything that changes the command line or the
output format, which people may already script against.

Every change must pass:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Our Rust style

Some of these are aspirational: if you find code that breaks them, a patch is
welcome.

### Don't panic on what the world hands you

A user's input or a file system's state must never crash sizescan. Return or
report the error instead. Use `.unwrap()` only where failure means a bug
elsewhere (a poisoned lock, a thread that panicked), never on I/O.

### Exit in one place

Only `main` decides how sizescan ends: `fail()` for errors that stop a run
before it starts (a bad argument, a root that doesn't exist). Everything after
the scan begins is reported, not fatal.

### No `unsafe`

There is none today. If a platform ever needs FFI, keep it minimal, behind
`#[cfg(...)]`, and explain every block with a `// SAFETY:` comment.
Performance is almost never a good enough reason.

### No dependencies without discussion

Being std-only is a feature: quick builds, a small binary, nothing to audit.
If a dependency is truly worth it, propose it in an issue first. Its license
must be compatible with Apache-2.0 (MIT, Apache-2.0, BSD, ISC, Zlib or similar).
Strongly reciprocal licenses such as GPL or LGPL are not.

### Paths are not strings

Keep paths as `Path`/`OsStr`, because names are not always valid UTF-8.
Convert to text only to print, where a lossy conversion is fine.

### Comments explain why

Write comments that say *why* the code is the way it is. If you feel you must
describe *what* it does, better names are usually the fix. When you change
code, update its comments: an outdated comment is worse than none.

### Tests

The test suite is still young. Any change that can be tested should add a test,
using plain `#[test]` (no test frameworks, see the dependency rule).

## Platforms

Code must compile without warnings on Windows, Linux and macOS. Put
platform-specific behaviour behind `cfg` (see `COUNT_BYTES` in `src/main.rs`)
and say in a comment why the platforms differ.

For performance changes, measure before and after on a real tree, cold and warm,
and put the numbers and your setup in the pull request.

## AI policy

AI-assisted contributions are welcome, under the same standards as any other.
You are responsible for what you submit: understand every line and be able to
explain it in review. Make sure nothing is copied from GPL-licensed tools such
as GNU `du`; AI assistants can reproduce such code verbatim. Keep patches small
and review the diff yourself first. Reviewers are there to check a person's
work, not to be an LLM's first reader.

## Git etiquette

### Commits

- Make small, atomic commits, and keep history clean.
- Start the summary with the part you changed:

  ```
  scan: share the folder stack with the counting pass
  progress: clear the line before printing an error
  report: align sizes in the files list
  README: document -p
  ```

- Don't move code around in a commit that also changes it. If something needs
  moving, do that in its own commit.

### Pull requests

- Give the title the change, not the ticket: `report: sort ties by name`, not
  `Fix #12`.
- One change per pull request. A few small ones get merged faster than one
  large one.
- Update the README when behaviour changes.
- Resolve merge conflicts on your branch, by merge or rebase as you prefer. Ask
  if you get stuck.
- No need to ping for a review right away. If a few days pass without one, a
  friendly nudge is fine.

## Licensing

sizescan is licensed under the [Apache License 2.0](LICENSE). By contributing,
you agree that your contribution is licensed the same way (section 5 of the
license). You keep your copyright; no assignment is needed.
