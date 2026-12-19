# Expected import results (golden files)

For every file in `../ffs-sample/` this folder holds the JSON job that
`artsync import-ffs` is expected to produce, following the rules in
`doc/spec/09-freefilesync-import.md`.

Conventions:
- `imported_from` is relative to `tests/fixtures/`; a real import stores the absolute path.
- `target_device` is `null` because FreeFileSync stores no UUID (it is determined on the first compare).
- Fields without a FreeFileSync counterpart carry the artsync defaults (spec 03).

When the rules in spec 09 change, these files are updated deliberately.
