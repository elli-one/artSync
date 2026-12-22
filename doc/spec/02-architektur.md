# 02 – Architektur

## Grundsatz

Die gesamte Logik liegt in `artsync-core`. GUI, CLI und Daemon sind dünne Schichten, die
nur die Core-API benutzen. Jede Stufe der Pipeline erzeugt Daten, die man anzeigen,
serialisieren und testen kann.

## Sprachkonvention

Code, Kommentare (auch Doc-Kommentare), Bezeichner, Commit-Meldungen, Fehlermeldungen
und die Oberfläche sind **englisch**, weil das Projekt öffentlich werden soll. Die
Spezifikation in `doc/spec/` ist vorerst deutsch.

## Pipeline

```
 Job (Config)
    │
    ▼
 ┌────────┐   ┌───────────┐   ┌────────┐   ┌──────────────┐   ┌────────────┐   ┌─────┐
 │  Scan  │──▶│ Vergleich │──▶│  Plan  │──▶│ Vorschau +   │──▶│ Ausführung │──▶│ Log │
 │ Q + Z  │   │  (Diff)   │   │        │   │ Overrides    │   │            │   │     │
 └────────┘   └───────────┘   └────────┘   └──────────────┘   └────────────┘   └─────┘
```

- **Scan:** liefert für Quelle und Ziel je einen sortierten Baum aus `Entry`.
- **Vergleich:** Merge-Join der beiden Bäume → `Vec<DiffItem>`.
- **Plan:** übersetzt Diffs in geordnete `PlanItem`s (Aktionen), berechnet Summen und Platzbedarf.
- **Vorschau/Overrides:** Benutzer sieht den Plan, kann einzelne Aktionen ändern.
- **Ausführung:** arbeitet den Plan ab, meldet Fortschritt, ist abbrechbar und pausierbar.
- **Log:** strukturiertes Protokoll jedes Laufs.

## Cargo-Workspace

```
artsync/
├── Cargo.toml              # [workspace]
├── crates/
│   ├── artsync-core/       # Scan, Diff, Plan, Executor, Safety
│   ├── artsync-config/     # Job-/Gruppen-Definitionen (JSON, serde), UI-State
│   ├── artsync-import-ffs/ # Import von FreeFileSync-XML (.ffs_batch/.ffs_gui), siehe 09
│   ├── artsync-cli/        # Binary `artsync`
│   ├── artsync-gui/        # Binary `artsync-gui` (egui)
│   └── artsync-daemon/     # Binary `artsync-daemon`: Zeitpläne, Geräte, Socket, Tray
├── doc/spec/               # diese Dokumente
└── tests/                  # Integrationstests mit temporären Verzeichnisbäumen
```

## CLI (früh verfügbar)

```
artsync scan       <pfad>                 # Statistik, Benchmark
artsync plan       <job> [--json]         # Dry-Run: zeigt Aktionen
artsync run        <job|gruppe>… [--yes]  # führt nacheinander aus; --all-jobs: alle
artsync list jobs                         # Tabelle: Name, Quelle, Ziel, letzter Lauf
artsync jobs                              # listet Job-IDs (Gruppe/Job)
artsync log        [<job|gruppe>] [--last | --open] [--problems] [-n N]   # Historie
artsync import ffs <ordner> [--dry-run] [--overwrite]   # FreeFileSync-Jobs übernehmen (09)
artsync-daemon     run | install | uninstall | status   # Hintergrunddienst (05)
```

`<job>` ist entweder ein Jobname (`Gruppe/Job`) oder ein Pfad zu einer Job-Datei.

## Threading / Nebenläufigkeit

**Entschieden:** Core mit Threads + rayon + Channels, kein tokio im Core.

- **Scan:** parallel; Quelle und Ziel gleichzeitig, außer sie liegen auf derselben Festplatte.
  Threads ohne `--threads`, je Seite nach Datenträger: Festplatte 1, SSD/NVMe/Speicher einer je
  CPU, SMB/NFS einer je CPU bis höchstens 32, unbekannt höchstens 4.
  Erkannt über `/sys` (Partition, dm, md, loop, alle Geräte eines btrfs) und die Drehzahl aus
  udev, die Vorrang vor `queue/rotational` hat. Es zählt der Datenträger des
  Wurzelverzeichnisses, auch wenn der Scan weitere Dateisysteme betritt.
- **Ausführung:** ein Worker-Pool pro Job; Anzahl paralleler Kopien konfigurierbar
  (HDD: 1–2, SSD/NVMe: mehr).
- **Mehrere Jobs:** Job-Queue mit Limit pro physischem Ziel-Datenträger
  (zwei Jobs auf dieselbe HDD konkurrieren sonst um die Kopfbewegungen).
- **Kommunikation:** Fortschritt und Ereignisse über `crossbeam-channel`,
  Abbruch und Pause über einen gemeinsamen Steuer-Zustand (Cancel-/Pause-Token).
- **io_uring:** wird getestet (Benchmark-Phase), hinter einer Abstraktion, damit der
  normale Pfad (`copy_file_range` bzw. read/write) unverändert bleibt.

## Walker

### Bewertung walkrs (immich-app/walkrs)

Quellcode angesehen (Stand 2026-12-19):

- Komplett in **Rust** geschrieben, **MIT-Lizenz** (`LICENSE`). Ausgeliefert wird es als
  Node.js-Paket: Die öffentlichen Funktionen sind über `napi` für JavaScript exportiert,
  und das Crate ist nicht auf crates.io (`publish = false`). Als normale Cargo-Abhängigkeit
  ginge es nur per Git und zieht dann `napi` und `tokio` mit. Sinnvoller ist es, die Teile
  zu übernehmen (MIT erlaubt das, mit Copyright-Hinweis).
- Baut auf dem `ignore`-Crate aus ripgrep auf (`WalkBuilder::build_parallel`).
- Interessant ist `walk_ordered.rs`: ein eigener paralleler Walker, der **sortiert**
  ausgibt, mit Read-Ahead-Fenster pro Thread. Genau das braucht der Merge-Join.
- Exclusion-Patterns mit eigenem Matcher, **case-insensitive**. Das passt gut zu den
  FreeFileSync-Filtern, die ebenfalls case-insensitive sind (siehe 09).
- Liefert nur Pfade (und mtime für Dateien), keine vollständigen stat-Daten
  (Größe, mode, uid/gid, dev/ino).
- Gemessen: 11 Mio. Dateien über NFS in < 30 s mit 32 Threads (laut README).
- Weitere Ideen in `walk_ordered.rs`, die sich lohnen:
  - sehr große Verzeichnisse werden in Stücke (512 Einträge) geteilt und parallel bearbeitet,
  - Verzeichnisse werden ohne Folgen von Symlinks geöffnet (`O_NOFOLLOW`), sicher gegen
    Austausch während des Scans,
  - gestreamte, sortierte Ausgabe mit begrenztem Read-Ahead-Fenster statt Gesamtliste
    im Speicher (interessant für den Fast Mode und sehr große Bäume).

### Entscheidung

walkrs nicht als Abhängigkeit nutzen, sondern als **Vorlage**:

- Eigener Walker in `artsync-core`, aufgebaut auf `ignore` (MIT/Unlicense) oder direkt auf
  `rustix` (`getdents64` + `statx`).
- Den Ansatz von `walk_ordered.rs` übernehmen (paralleles Lesen, sortierte Ausgabe,
  Read-Ahead), erweitert um vollständige `statx`-Daten und `st_dev`-Prüfung.
- Übernommener Code wird mit Herkunft und Copyright-Hinweis (Immich, MIT) gekennzeichnet.
- Benchmark in Phase 1: eigener Walker gegen `jwalk`, `ignore` und FreeFileSync.

## IPC GUI ↔ Daemon

**Entschieden:** kein D-Bus. Unix-Socket mit JSON.

Umgesetzt als **JSON-Zeilen** auf `$XDG_RUNTIME_DIR/artsync.sock`: eine Anfrage je Zeile, eine
Antwort je Anfrage (`artsync-daemon`: `protocol`). Gegenüber HTTP/REST (`axum`, `hyperlocal`,
`tokio`) entfällt ein ganzer Stapel an Abhängigkeiten, und es gibt keine Clients außer den eigenen.

- **Eine Engine für beide:** `artsync-core` enthält `task` (ein Job, der verglichen wird oder
  läuft, mit Zustand und Fragen), `queue` und `engine` (startet Aufgaben, hält je Job die
  letzte). Der Dienst hat eine Engine, die GUI eine eigene. Läuft der Dienst, startet die GUI
  alles dort, sonst bei sich.
- **Spiegel:** Für jede Aufgabe des Dienstes hat die GUI eine Aufgabe gleichen Typs, deren Zustand
  nachgeführt wird. Die Ansichten unterscheiden nicht, wo etwas läuft.
- **Anfragen:** `Hello` (Protokollversion, PID, Verzeichnisse), `Sync` (wartet auf Änderungen, ein
  Long Poll), `Plan` (nur wenn es einen neuen gibt), `Start`, `Command` (Stopp, Pause, Antwort).
- **Bestätigter Plan:** Die GUI schickt nur die Nummer des Vergleichs und die Entscheidung des
  Benutzers. Kennt der Dienst den Vergleich nicht (mehr), vergleicht er neu und fragt noch einmal.
- **Schutz:** Socket mit Rechten 0600, Prüfung der UID auf beiden Seiten, ein Dienst je
  Einstellungsverzeichnis (Sperrdatei). Bei anderer Protokollversion oder anderen Verzeichnissen
  benutzt die GUI den Dienst nicht und sagt warum.

## Kandidaten für Crates

| Zweck | Crate |
|---|---|
| Verzeichnis-Walk | eigener Walker auf `ignore` oder `rustix`; Vorlage walkrs |
| Filter | `globset` oder eigener Matcher (case-insensitive, FFS-kompatibel) |
| Zeitstempel | `filetime` |
| xattrs | `xattr` |
| Low-level FS (copy_file_range, FICLONE, statx) | `rustix`, `nix` |
| io_uring (Test) | `io-uring` |
| Hash | `blake3` |
| Config | `serde`, `serde_json` |
| FFS-Import | `roxmltree` (nur lesend; unbekannte Elemente lassen sich melden) |
| Zustand (Fast Mode) | eigene Datei je Job, keine DB: sie wird immer ganz gelesen und ganz geschrieben (05) |
| Logging | `tracing`, `tracing-subscriber` |
| Fehler | `thiserror` (core), `anyhow` (bins) |
| Tests | `tempfile`, `proptest`, `assert_fs` |
| IPC | JSON-Zeilen über Unix-Socket (`serde_json`, `std`) |
| Benachrichtigung | `notify-rust` |
| Tray | `ksni` (StatusNotifierItem) |

## Ergänzungen

<!-- Platz für eigene Punkte -->
