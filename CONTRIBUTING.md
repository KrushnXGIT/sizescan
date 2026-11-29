# Contributing

Thanks for your interest in contributing to **SizeScan**.

Contributions are welcome, including bug fixes, performance improvements, documentation, and feature proposals.

## Development Setup

Requirements:

- Rust toolchain
- Git

Clone the repository:

```sh
git clone https://github.com/YOUR_USERNAME/sizescan.git
cd sizescan
```

Build the project:

```sh
cargo build
```

Run locally:

```sh
cargo run -- [PATH]
```

## Development Checks

Before submitting changes, run the available checks:

```sh
cargo fmt --check
cargo clippy --all-targets --all-features
cargo test
```

For performance-related changes, benchmark against representative directory trees and document the environment and methodology where relevant.

## Guidelines

### Code

- Keep implementations simple and focused.
- Prefer standard-library solutions where practical.
- Avoid unnecessary dependencies.
- Preserve cross-platform compatibility where possible.
- Keep concurrency behavior understandable and correct.
- Handle filesystem errors without unnecessarily aborting the scan.
- Avoid changing established CLI behavior without discussion.

### Performance

Performance improvements should consider more than throughput:

- Memory usage
- Thread contention
- Directory distribution
- Large directory trees
- Filesystem latency
- Workload scalability

Avoid optimizations that compromise correctness or readability without measurable benefit.

### Issues

When reporting a bug, include:

- Operating system
- Rust version
- Command used
- Expected behavior
- Actual behavior
- Relevant output or error messages

For performance reports, include approximate filesystem size, file count, directory structure, and scan configuration when possible.

## Pull Requests

1. Fork the repository.
2. Create a focused branch.
3. Make your changes.
4. Run formatting, linting, and tests.
5. Update documentation if behavior changes.
6. Submit a pull request with a clear description.

Keep pull requests focused on a single change where possible.

## Scope

Features that align with SizeScan's core goals are encouraged:

- Accurate disk usage analysis
- Efficient directory traversal
- Low overhead
- Useful CLI output
- Cross-platform behavior
- Clear and maintainable implementation

For larger changes, open an issue first to discuss the approach.

---

Thanks for helping make SizeScan better.
