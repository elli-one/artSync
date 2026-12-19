# 07 – Roadmap

Jede Phase endet mit einem benutzbaren, getesteten Stand.

## Phase 0 – Grundlagen

- [x] Workspace anlegen, Crates (CI-Workflow noch offen; fmt, clippy, test laufen lokal)
- [x] Datenmodell (03) festziehen (Job/Settings; Diff/Plan-Typen kommen mit Phase 2)
- [x] Job-Format (JSON, eine Datei pro Job, Ordner = Gruppe) festziehen
- [ ] JSON-Schema (`artsync schema`)
- [x] Offene Fragen (08) entscheiden, soweit nötig

**Meilenstein:** `cargo test` läuft, Config wird gelesen und validiert.

## Phase 1 – Scanner

- [x] Paralleler Walk, sortierte Ausgabe (eigene Umsetzung mit rayon, ohne Code aus walkrs)
- [ ] Ideen aus walkrs prüfen und ggf. übernehmen (MIT): Aufteilen großer Verzeichnisse,
      `O_NOFOLLOW` beim Öffnen, gestreamte Ausgabe; Entscheidung nach Benchmark
- [x] Filter (exclude/include), Syntax glob und ffs, Größenfilter
- [x] `one_filesystem`, Symlink-Behandlung (inkl. Schleifenerkennung), Sonderdateien als `Other`
- [x] Fehler sammeln statt abbrechen
- [x] `artsync scan <pfad>` mit Statistik und Laufzeit, `--job`, `--json`, `--list`
- [ ] Benchmark mit echten Datenbeständen (NVMe, USB-HDD, NAS): eigener Walker vs. `ignore`, `jwalk`, FreeFileSync

**Meilenstein:** Scan ist mindestens so schnell wie FreeFileSync.

## Phase 2 – Vergleich und Plan (Dry-Run)

- [ ] Merge-Join, DiffKind/DiffReasons
- [ ] mtime-Toleranz, Sommerzeit-Versatz
- [ ] Case-Insensitivity-Erkennung des Ziels, `RenameCase` (Quelle hat Vorrang)
- [ ] Plan-Erzeugung mit korrekter Reihenfolge
- [ ] Zusammenfassung, Platzprüfung
- [ ] `artsync plan <job>` (Text + JSON)

**Meilenstein:** Dry-Run zeigt korrekt, was passieren würde.

## Phase 3 – Ausführung

- [ ] Sicheres Kopieren (Temp + fsync + rename)
- [ ] `copy_file_range`, Reflink, Sparse
- [ ] Metadaten
- [ ] Löschen (Standard) / Versionierung als Option / Aufräumen
- [ ] Sicherheitsnetz (UUID, leere Quelle, Löschschwelle, Überlappung)
- [ ] Fortschritt-Events, Abbruch, Pause/Fortsetzen
- [ ] Platzmangel (`ENOSPC`): Pause bzw. sauberer Abbruch in der CLI
- [ ] Fehler überspringen, Lauf-Status `success`/`warnings`/`failed`/`aborted`, Exit-Codes
- [ ] fsync-Modi (`per_file`, `end_of_run`, `off`)
- [ ] Property-Tests: zufällige Bäume → nach Lauf Ziel == Quelle
- [ ] Tests: Abbruch mitten im Lauf, Toleranzfälle, Typwechsel

**Meilenstein:** `artsync run <job>` wird für echte Backups eingesetzt.

## Phase 4 – Jobs, Logs, Hooks, FFS-Import

- [ ] Mehrere Jobs, Gruppen (Ordnerstruktur)
- [ ] `artsync import-ffs <ordner>` mit `--dry-run` und Importbericht (09)
- [ ] Pre-/Post-Hooks
- [ ] Logs: JSONL intern, HTML-Log pro Lauf, Aufbewahrung (`keep_successful`, `keep_days`), Historie
- [ ] `artsync jobs`, `artsync log`

## Phase 5 – GUI

- [ ] Jobliste nach SyncBack-Vorbild (englische UI)
- [ ] Import-Dialog beim ersten Start
- [ ] Vergleichsansicht mit Filtern und Overrides
- [ ] Fortschritt
- [ ] Job-Editor
- [ ] Persistenter UI-Zustand

**Meilenstein:** FreeFileSync wird nicht mehr gebraucht.

## Phase 6 – Parallelität und Automatisierung

- [ ] Job-Queue mit Limits pro Ziel-Datenträger
- [ ] Daemon (systemd-User-Service), GUI als Client
- [ ] Zeitpläne
- [ ] Start beim Einstecken eines bestimmten Laufwerks (udev/UDisks2)
- [ ] Benachrichtigungen, Tray

## Phase 7 – Extras

- [ ] Fast Mode (Zustands-DB)
- [ ] Hash-Verifikation
- [ ] Vergleich per Hash
- [ ] SFTP-/SMB-Ziele direkt
- [ ] io_uring-Pfad testen und gegen `copy_file_range` messen
- [ ] ggf. bidirektionaler Sync

## Phase 8 – Paketierung

- [ ] `cargo install`
- [ ] `.deb` (z. B. `cargo-deb`) für Linux Mint/Debian
- [ ] Flatpak (Hinweis: Sandbox braucht Dateisystem-Zugriff `--filesystem=host`, Hooks und `CAP_CHOWN` sind dort eingeschränkt)

## Ergänzungen

<!-- Platz für eigene Punkte -->
