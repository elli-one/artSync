# artsync

Mirror backup tool for Linux, written in Rust. Licensed under MIT.

artsync mirrors a source directory 1:1 to a target directory. Before anything is
changed, both sides are scanned and every difference and planned action is shown.
It is inspired by SyncBackSE (Windows) and meant as a replacement for FreeFileSync.

Specification (German): [doc/spec/README.md](doc/spec/README.md)

## Status

| Phase | Scope | Status |
|---|---|---|
| 0 | Workspace, job model (JSON), validation | done |
| 1 | Filters (glob + FreeFileSync syntax), parallel sorted scanner, `artsync scan` | first version, benchmarks on real data pending |
| 2 | Compare, plan (dry run), `artsync plan` | done |
| 4 | Import of FreeFileSync jobs (`artsync import ffs`, brought forward) | done, the rest of phase 4 is open |
| 3+ | Execution, fast mode, logs, GUI | open |

## Crates

| Crate | Contents |
|---|---|
| `artsync-config` | Job and settings model, loading/saving, group hierarchy |
| `artsync-core` | `Entry`, `Filter`, `scan`, `compare`, `plan`, target filesystem properties |
| `artsync-import-ffs` | Import of FreeFileSync jobs |
| `artsync-cli` | The `artsync` binary |

## Build and test

```sh
cargo build --release
cargo test
cargo clippy --all-targets
```

## Usage (so far)

```sh
# Scan a directory, print statistics and timing
target/release/artsync scan /home/user/development

# With filters (FreeFileSync syntax, as used by imported jobs)
target/release/artsync scan /home/user/development --syntax ffs \
    --exclude '*/node_modules' --exclude '*/build' --exclude '*.obj'

# Take source and filters from a job file
target/release/artsync scan --job tests/fixtures/ffs-expected/NAS-Backup/NAS-development.json

# Limit threads (e.g. to compare HDD behaviour), list all entries, JSON output
target/release/artsync scan /path --threads 4 --list
target/release/artsync scan /path --json

# Import FreeFileSync jobs (.ffs_gui, .ffs_batch); subfolders become groups. The original
# files are only read. Existing jobs are kept unless --overwrite is given; --dry-run only
# shows the result. Deviations from FreeFileSync are listed for each job.
target/release/artsync import ffs path/to/ffs-jobs --dry-run
target/release/artsync import ffs path/to/ffs-jobs

# Dry run: show what a run of a job would do. Nothing is changed, and there is no
# command that executes a plan yet.
target/release/artsync plan NAS-Backup/NAS-development --dir tests/fixtures/ffs-expected
target/release/artsync plan path/to/job.json --summary
target/release/artsync plan path/to/job.json --json

# Table of all jobs (default: ~/.config/artsync/jobs): name, source, target, last run.
# The last run is always "never" until jobs can be executed; a dry run does not count.
target/release/artsync list jobs --dir tests/fixtures/ffs-expected

# List job IDs as used by `plan`, and check a job file
target/release/artsync jobs --dir tests/fixtures/ffs-expected
target/release/artsync check tests/fixtures/ffs-expected/Disk-Backup/Disk-ai.json
```

Exit codes: 0 = ok, 1 = finished with errors (e.g. unreadable directories), 2 = aborted.
`import` returns 1 if a file could not be imported; the others are imported regardless.
`plan` also returns 1 if there are conflicts or serious warnings (source empty, too many
deletions, not enough space).

## Conventions

Code, comments, identifiers, commit messages and the user interface are in English.
The specification in `doc/spec/` is currently written in German.
