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
| 3 | Execution, safety rules, versions, history, `artsync run` | done; values for slow targets not measured yet |
| 4 | Groups, hooks, logs, `artsync log`, import of FreeFileSync jobs | done |
| 3b | Fast mode | done; not measured yet on NAS and USB targets |
| 5 | Graphical interface, `artsync-gui` | done; first version |
| 6 | Queue per target device, background service, schedules, start when a device is connected, notifications, tray | done; not used for longer yet |
| 7 | Comparison of contents, verified copies | done; no direct SFTP/SMB targets |
| 8 | Packages: `cargo install`, `.deb`, Flatpak | done; Flatpak not built with `flatpak-builder` yet |

## Crates

| Crate | Contents |
|---|---|
| `artsync-config` | Job and settings model, loading/saving, group hierarchy |
| `artsync-core` | `Entry`, `Filter`, `scan`, `compare`, `plan`, `exec`, safety rules, logs, history, fast mode |
| `artsync-import-ffs` | Import of FreeFileSync jobs |
| `artsync-cli` | The `artsync` binary |
| `artsync-daemon` | The `artsync-daemon` binary (background service) and the connection to it, needs Rust 1.87 |
| `artsync-gui` | The `artsync-gui` binary (egui), needs Rust 1.95 |

## Build and test

```sh
cargo build --release
cargo test
cargo clippy --all-targets
```

## Installation

**Debian, Ubuntu, Linux Mint** (all programs, menu entry, service):

```sh
cargo install cargo-deb
packaging/deb.sh                # → target/debian/artsync_<version>_amd64.deb
sudo apt install ./target/debian/artsync_*_amd64.deb
artsync-daemon install          # optional: switch on the background service for you
```

The package needs a libc at least as new as the one of the system it was built on. After an
update, `systemctl --user restart artsync` starts the new version of the service. Before removing
the package, call `artsync-daemon uninstall`. Jobs, settings and logs are never touched.

**With cargo** (Rust 1.95, any distribution; without menu entry and icon):

```sh
cargo install --locked --path crates/artsync-cli      # artsync
cargo install --locked --path crates/artsync-daemon
cargo install --locked --path crates/artsync-gui
```

**Flatpak** (graphical interface and `artsync`, without the service):

```sh
flatpak install flathub org.flatpak.Builder org.freedesktop.Sdk//26.08 \
    org.freedesktop.Sdk.Extension.rust-stable//26.08
flatpak run org.flatpak.Builder --user --install --force-clean target/flatpak \
    packaging/flatpak/io.github.elli_one.artsync.yml
flatpak run io.github.elli_one.artsync
```

It uses the same jobs, history and logs as the other packages, and has access to all files and
devices. Limits of the sandbox:

- No background service, so no schedules and no start when a device is connected.
- Commands of a job run inside the sandbox, where most programs of the system are missing.
- Owners cannot be kept, not even as root. `/tmp` and system directories such as `/usr` and
  `/etc` are not those of the system, so they cannot be backed up.

## Graphical interface

`target/release/artsync-gui` uses the same job files, safety rules, history and logs as the
command line. **Jobs**, **History**, **Import** and **Settings** are at the top right. Every job
that is compared, run or edited gets a tab of its own below them.

- **Jobs**: all jobs in their groups, with the last run and whether the target is connected.
  A double click compares; nothing is changed. **New group** creates a group, if you like
  together with its first job; empty groups can be deleted in their context menu. There, you can
  also rename a group, give it colors, and enable or disable all of its jobs. Jobs can have a
  symbol. Jobs without a successful run for more than 7 days are marked in *Last run*, in red after
  twice as long; groups show how many there are. *Settings* and the context menu of a group
  (**Outdated backups…**) change the number of days.
  **Run** starts at once; you are only asked if a safety rule is violated or commands are
  not approved. *Settings* can turn on a confirmation before every run.
- **Compare**: every planned action, filtered, searched, as a list or a tree. The context menu
  leaves entries or whole folders out of this run, together with everything that depends on
  them, or adds a permanent exclude rule (this entry, this name, this extension, a folder above
  it, or edited by hand). Space, numbers and warnings follow immediately.
- **Run**: progress, pause, stop. If the target is full, the run waits until there is space.
  Several jobs or groups run one after the other, or at the same time if their target devices
  are different, optionally without questions; a job that violates a safety rule is then not executed.
- **Edit**: all options of a job on one page.
- **History**: past runs, their errors and logs. **Import**: jobs of FreeFileSync, with a preview.
- **Settings**: five color themes, each light and dark, sizes, parallel jobs, notifications, logs.
  Changes apply at once.

Without the background service, closing the window ends runs properly after asking. With it, they
go on. The layout is stored in
`~/.config/artsync/ui-state.json`.

## Background service

`artsync-daemon` runs jobs without a window. It is a systemd service of the user:

```sh
target/release/artsync-daemon install     # now and with every login; remembers this path
target/release/artsync-daemon status
target/release/artsync-daemon uninstall
journalctl --user -u artsync              # what it reports
```

While it is running, it does everything that is started in the GUI; without it, the GUI works on
its own. The command line is independent of it. After an update, run `install` again.

- **Schedule** (editor of the job, or context menu of a group): at certain times, optionally only
  on some days, once a month, or every few hours. If the computer was off or asleep, the job runs
  once, about 3 minutes after it is on again (`catch_up`).
- **When the target device is connected**: offer to run the job, or run it. This needs
  `target_device`, and the device has to be mounted automatically at the path of the target.
- Jobs then run without asking, like with `--yes`: what violates a safety rule is not executed. A
  job with commands only starts if they were approved in its editor; if a command is changed, it
  has to be approved again.
- **Notifications** appear if something was not successful. `settings.json`:
  `"notifications": "never" | "problems" | "all"`.
- **Queue**: one run per target disk or server, four altogether
  (`"queue": { "max_parallel": 4, "per_device": 1 }`).
- The symbol in the panel shows and stops runs, and starts jobs without asking.

```json
"automation": {
  "schedule": { "when": { "every": "day", "at": ["18:00"], "weekdays": ["mon", "fri"] } },
  "on_connect": "ask"
}
```

`every` can also be `month` (`"day": 1, "at": "18:00"`) or `hours` (`"hours": 6`). A schedule in
the `group.json` of a group applies to all of its enabled jobs. The service only works while you
are logged in, unless you enable lingering (`loginctl enable-linger`).

## Usage (so far)

```sh
# Scan a directory, print statistics and timing
target/release/artsync scan /home/user/development

# With filters (FreeFileSync syntax, as used by imported jobs)
target/release/artsync scan /home/user/development --syntax ffs \
    --exclude '*/node_modules' --exclude '*/build' --exclude '*.obj'

# Take source and filters from a job file
target/release/artsync scan --job tests/fixtures/ffs-expected/NAS-Backup/NAS-development.json

# Set the number of threads (see "Threads"), list all entries, JSON output
target/release/artsync scan /path --threads 4 --list
target/release/artsync scan /path --json

# Import FreeFileSync jobs (.ffs_gui, .ffs_batch); subfolders become groups. The original
# files are only read. Existing jobs are kept unless --overwrite is given; --dry-run only
# shows the result. Deviations from FreeFileSync are listed for each job; the report is also
# saved as ~/.local/state/artsync/import-<date>.log.
target/release/artsync import ffs path/to/ffs-jobs --dry-run
target/release/artsync import ffs path/to/ffs-jobs

# Dry run: show what a run of a job would do. Nothing is changed.
target/release/artsync plan NAS-Backup/NAS-development --dir tests/fixtures/ffs-expected
target/release/artsync plan path/to/job.json --summary
target/release/artsync plan path/to/job.json --json

# Read both sides completely and compare the contents: finds damaged files, too
target/release/artsync plan NAS-Backup/NAS-development --contents

# Execute a job: shows source, target, deletions and the summary, asks, then copies.
# Ctrl-C stops cleanly; the next run does the rest.
target/release/artsync run NAS-Backup/NAS-development
target/release/artsync run path/to/job.json --yes      # do not ask, for scripts
target/release/artsync run path/to/job.json --yes --allow-hooks   # job with commands

# Several jobs, whole groups or everything, one after the other
target/release/artsync run NAS-Backup USB-Backup/USB-photos
target/release/artsync run --all-jobs --yes

# Past runs with results and logs; what went wrong last time
target/release/artsync log
target/release/artsync log NAS-Backup --problems -n 50
target/release/artsync log NAS-Backup/NAS-development --last      # or --open

# Table of all jobs (default: ~/.config/artsync/jobs): name, source, target, last run
# with its result; a dry run does not count.
target/release/artsync list jobs --dir tests/fixtures/ffs-expected

# List job IDs as used by `plan`, and check a job file
target/release/artsync jobs --dir tests/fixtures/ffs-expected
target/release/artsync check tests/fixtures/ffs-expected/Disk-Backup/Disk-ai.json
```

Exit codes: 0 = ok, 1 = finished with errors (e.g. unreadable directories), 2 = aborted.
`import` returns 1 if a file could not be imported; the others are imported regardless.
`plan` also returns 1 if there are conflicts or serious warnings (source empty, too many
deletions, not enough space, device not mounted).

`run` has its own exit codes: 0 = success, 1 = done with warnings, 2 = failed (at least one
entry could not be processed), 3 = aborted, refused by a safety rule or not confirmed.

## Groups

The folders below `~/.config/artsync/jobs` are groups. `plan` and `run` accept any number of
jobs and groups; a group includes its subgroups. If a job has the same ID as a group, `group/`
means the group.

- The jobs run one after the other, and each one asks before it starts (unless `--yes`).
- A job that fails or cannot start, e.g. because its disk is not connected, does not stop the
  others. Ctrl+C ends the current one and starts no more.
- Disabled jobs are skipped. A table with all results is shown at the end; the exit code is
  the highest of all jobs.
- `--allow-deletions`, `--delete-first`, `--create-target`, `--allow-changed-device` and
  `--allow-unmounted-source` are only accepted for a single job.

The order is alphabetical, first the jobs, then the subgroups. To change it, create
`group.json` in the folder. What is not listed follows afterwards:

```json
{ "order": ["photos", "music", "Subgroup"] }
```

`"run_sequential": false` lets the GUI and the service run jobs with different target devices at
the same time, and `"schedule"` starts the group by itself (see "Background service").

## Safety rules of `run`

A run does not start if

- the source is empty or missing, or source and target overlap,
- the target is not mounted: the path is below a mount point from `/etc/fstab`, `/mnt`,
  `/media` or `/run/media`, but no device is mounted there (the same applies to the source,
  unless `--allow-unmounted-source` is given),
- the target is not on the device given in `target_device`, or on another one than in the
  last run (`--allow-changed-device`),
- the target directory does not exist (`--create-target`),
- there is not enough space. If it would fit after deleting surplus files,
  `--delete-first` does that before copying,
- more than `safety.max_delete_percent` of the target would be deleted. In a terminal, the
  number of deletions has to be typed; `--yes` needs `--allow-deletions N` in addition.

If anything in the source cannot be read or copied, surplus files are not deleted in this
run. Files are written to a temporary file and renamed, so an interruption never leaves a
half-written file under its final name. The history of all runs is in
`~/.local/state/artsync/history.jsonl`.

## Pausing

In a terminal, `p` + Enter pauses a run and Enter continues it. If the target is full, the run
pauses too, so that you can make room (`behaviour.on_target_full = "pause"`, the default).
With `--yes` or without a terminal, a run never waits: a full target aborts it.

## Commands of a job (hooks)

`hooks.pre`, `hooks.post_success`, `hooks.post_error` and `hooks.post` are lists of shell
commands. Imported FreeFileSync jobs may
contain some. `plan` only shows them. `run` shows them and asks before the first one is
executed; scripts need `--allow-hooks` in addition to `--yes`. `--no-hooks` runs the job
without them.

- `pre` runs before source and target are scanned, so it can mount a drive or write a dump.
  All safety checks come afterwards. If a command fails, the run does not start.
- `post_success` runs after "success" and "warnings", `post_error` after everything else.
- `post` runs after these in any case, even if the run failed, was cancelled or did not start
  after `pre`. A failed command there makes the result at least "warnings".
- The commands are run by `/bin/sh` in `/`, without a terminal and input. A command is stopped
  after `hooks.timeout_s` seconds (default 3600, 0 = no limit) or with Ctrl+C.
- `{date}` is replaced by the start time (`2026-12-22_153000`). Variables: `ARTSYNC_JOB`,
  `ARTSYNC_JOB_FILE`, `ARTSYNC_SOURCE`, `ARTSYNC_TARGET`, `ARTSYNC_HOOK` (`pre` or `post`) and,
  for `post`, `ARTSYNC_STATUS` (`success`, `warnings`, `failed`, `aborted`, `not_started`).

Output and result are in the log.

## Hard links

With `behaviour.hardlinks = true`, files that are hard links of each other in the source become
hard links in the target. If the target does not support them (FAT, exFAT, some network
shares), they are copied separately. Whatever the setting, overwriting a file never changes
other files in the target that are linked to it.

## Slow targets

USB hard disks, above all those with shingled recording (SMR), cannot keep up with the cache of
the system. By default, artsync waits for the disk after every 256 MiB, so that the progress is
real and the end of a run does not take minutes. `behaviour.slow_target` limits more strictly how
much is waiting to be written:

| Value | Behaviour |
|---|---|
| `off` | normal writing (default) |
| `bounded` | waits for the disk after each block (`slow_block_mib`, 16); one file at a time |
| `smr` | also pauses when the disk collapses (`slow_pause_s`, 30); new files before changed ones |
| `auto` | known SMR disk: `smr`; other USB hard disk: `bounded`, and `smr` if it collapses; else `off` |

**The thresholds for a collapse are cautious guesses and have not been measured on a real disk.**
Known SMR disks are listed in `crates/artsync-core/src/smr-models.txt`.

Independent of artsync, Linux 6.2 and newer can limit the cache of one device (as root, until
it is unplugged; `MAJ:MIN` as shown by `lsblk`):

```sh
echo 1 > /sys/class/bdi/MAJ:MIN/strict_limit
echo 268435456 > /sys/class/bdi/MAJ:MIN/max_bytes
```

## Contents: comparison and verification

Normally, files are compared by size and time. Two settings look at the contents instead:

- `compare.method = "hash"`, or `--contents` for a single `plan` or `run`: files of the same
  size are read on both sides and compared byte by byte. That takes as long as reading all of
  the data. If only the time differs, just the time is corrected.
  If files with the same size **and time** have other contents, the plan warns: either a program
  kept the time when changing the file, or one side is damaged. **A run overwrites the file in the
  target nevertheless**, so check the source first; the entry can be left out in the GUI.
  A file that cannot be read in the source is an error, and its copy is kept.
- `behaviour.verify = true` (default: off): every copy is written to the device, read again from
  there and compared with the source, before it replaces the old file. A bad copy is discarded and
  reported as an error (`behaviour.retry` applies). This takes about twice as long, with many small
  files longer. A cache in the drive itself cannot be bypassed.

Comparing contents turns fast mode off, because the target has to be read anyway.

## Fast mode

With `behaviour.fast_mode = true` (default: off), artsync remembers what the target contained
at the end of a run, and the next run only scans the source. That helps if scanning the target
takes long, as on a NAS or a USB hard disk.

- Every 10th run (`behaviour.full_scan_every`) and every run with `--full-scan` scans the target
  nevertheless. Entries that something else has changed since are then listed and repaired, and
  the result is "warnings".
- **Until then, changes that others make in the target may go unnoticed**, e.g. a damaged or
  deleted file. Do not use fast mode if other programs or computers write to the target.
- Before anything is changed, artsync looks at the root directory, 100 other entries and
  everything the plan is going to change. If anything is not as remembered, it scans the target.
- The target is also scanned after a run that failed or was interrupted, after a run of another
  job into the same directory, if the job was changed, and if another device is mounted.
- Not possible together with `compare.method = "hash"`, `metadata.xattr`, `metadata.acl` or `fsync = "off"`.

`plan` and `run` show whether the target was scanned, and why. The state is in
`~/.local/state/artsync/state/`; it can be deleted at any time.

## Threads

Without `--threads`, the storage decides how many threads scan it, separately for source and
target. `plan`, `run` and the log show the choice.

| Storage | Threads |
|---|---|
| hard disk | 1 |
| SSD, NVMe, memory | one per CPU |
| SMB, NFS | one per CPU, at most 32 |
| unknown, e.g. FUSE without a device | 4 (or fewer CPUs) |

Partitions, LUKS/VeraCrypt, LVM, RAID, loop devices and btrfs with several devices are traced
back to the disks; a single hard disk among them is enough to count as one. If source and target
are on the same hard disk, they are scanned one after the other. Some USB adapters report an SSD
as a hard disk; if the SSD does not reveal itself otherwise, use `--threads`.

Copying uses `behaviour.parallel_copies` of the job (default 2), whatever the storage, but one
at a time for slow targets.

## Logs

`run` writes a log to `~/.local/share/artsync/logs/` and
prints its path at the end:

- `<date>_<time>_<group>_<job>.html`: result, summary, errors, warnings and every single
  action, above all deleted and overwritten files. More than 10,000 actions of a kind are cut.
- the same name with `.jsonl`: always complete, one line per event with its time. It is
  written during the run, so it survives a crash; the next run of the job then creates the page.

Logs of successful runs are removed after the run, all others after 90 days. To change this,
create `~/.config/artsync/settings.json` (a job can override `keep_successful`):

```json
{ "logs": { "keep_successful": true, "keep_days": 90 } }
```

If the log cannot be created, the run does not start.

## Conventions

Code, comments, identifiers, commit messages and the user interface are in English.
The specification in `doc/spec/` is currently written in German.

The window contains the fonts Noto Sans and Noto Serif, which are licensed under the SIL Open Font
License (`crates/artsync-gui/assets/OFL.txt`).
