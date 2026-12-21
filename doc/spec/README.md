# artsync

Ein Spiegel-/Backup-Tool für Linux, geschrieben in Rust (Lizenz: MIT).
Inspiriert von SyncBackSE (Windows), als Ersatz für FreeFileSync.

**Kernaufgabe:** Quellpfad 1:1 auf einen Zielpfad spiegeln. Vorher werden Quelle und Ziel
untersucht, und alle Unterschiede und nötigen Aktionen werden angezeigt, bevor etwas passiert.

## Dokumente

| Datei | Inhalt |
|---|---|
| [01-vision-und-scope.md](01-vision-und-scope.md) | Ziele, Nicht-Ziele, Abgrenzung zu FreeFileSync/SyncBackSE |
| [02-architektur.md](02-architektur.md) | Workspace, Crates, Pipeline, Threading, Walker, IPC |
| [03-datenmodell.md](03-datenmodell.md) | Kerntypen: Entry, Action, Plan, Job; Ablage der Jobs |
| [04-vergleich-und-plan.md](04-vergleich-und-plan.md) | Scan, Vergleichsregeln, Plan-Reihenfolge |
| [05-ausfuehrung-und-sicherheit.md](05-ausfuehrung-und-sicherheit.md) | Kopieren, Metadaten, Versionierung, Fehler, Platzmangel, Sicherheitsnetz |
| [06-gui.md](06-gui.md) | Oberfläche (englisch), Ansichten, Toolkit egui |
| [07-roadmap.md](07-roadmap.md) | Phasen und Meilensteine |
| [08-offene-fragen.md](08-offene-fragen.md) | Getroffene und offene Entscheidungen |
| [09-freefilesync-import.md](09-freefilesync-import.md) | Import bestehender FreeFileSync-Jobs |

## Status

Phase 0 fertig, Phase 1 (Scanner) in erster Version, Phase 2 (Vergleich und Plan) fertig.
Der FFS-Import aus Phase 4 ist vorgezogen und fertig. Ausgeführt wird noch nichts (Phase 3). Siehe Projekt-README im Wurzelverzeichnis.

## Änderungsverlauf

### Runde 1 (2026-12-19) – Review-Kommentare eingearbeitet

- Einsatzszenario NAS-Mount → USB-HDD (01)
- walkrs bewertet; Walker-Ansatz festgelegt (02, 08)
- Jobs als JSON, eine Datei pro Job, Ordner = Gruppe (03, 08)
- Neues Dokument 09: Import aus FreeFileSync
- Schreibweise der Quelle hat Vorrang bei Groß-/Kleinschreibung (04)
- Platzmangel während des Laufs: Pause, in der GUI fortsetzen oder abbrechen (05)
- Fehlerbehandlung: überspringen, Lauf als fehlgeschlagen markieren, Log (05)
- Owner nach Möglichkeit kopieren, konfigurierbar (03, 05)
- UI auf Englisch, Jobliste nach SyncBack-Vorbild (06)
- Entscheidungen 1–10, 13, 14 eingetragen; 11 und 12 erklärt (08)

### Runde 2 (2026-12-19) – FreeFileSync-Beispieldateien ausgewertet

- 09 an XmlFormat 23 angepasst: Mirror-Erkennung über `<Differences>` statt `<Variant>`,
  weitere Elemente (`GridViewType`, `LogFolder`, `EmailNotification`) zugeordnet
- Vorschlag: FFS-Filtersyntax nativ unterstützen (`filter.syntax = "ffs"`) statt in Globs umwandeln (03, 08 Frage 18)
- Abschnitt „Befunde aus den Beispieldateien“ in 09
- Golden-Files: `tests/fixtures/ffs-expected/`

### Runde 3 (2026-12-19) – Entscheidungen 11, 12, 15–18 und Logs

- fsync: Standard `end_of_run` (05)
- Versionierung: Standard „nicht aufheben“ (`delete`), Versionierung als Option (03, 05);
  FFS `RecycleBin` wird beim Import zu `delete` mit Hinweis (09, Golden-Files angepasst)
- 15–18 wie vorgeschlagen
- Neu 19: HTML-Log pro Lauf, global, Logs erfolgreicher Läufe werden verworfen, Historie bleibt (03, 05, 06, 07)

### Runde 4 (2026-12-19) – Code-Start

- Workspace mit `artsync-config`, `artsync-core`, `artsync-cli`
- Phase 0 abgehakt, Phase 1 weitgehend (07)
- Sortierung komponentenweise und Include-Semantik festgehalten (04)

### Runde 5 (2026-12-19) – Messungen und langsame Ziele

- Scan-Messungen auf NAS (SMB) in 07; Grenze liegt beim Server, nicht im Scanner
- Fast Mode vorziehen? (08, Frage 20)
- Neu: Langsame Ziele (SMR/USB) – begrenzte Dirty-Daten, Schreiben in Schüben (05, 07, 08 Frage 21)

### Runde 6 (2026-12-21) – Phase 2 umgesetzt

- Vergleich, Plan und `artsync plan` (07); Datenmodell an den Code angepasst (03)
- Entscheidungen 22–24: Platzreserve, Rechte auf FAT/exFAT/SMB, `RenameCase` auf allen Zielen (08)
- Neu in 04: „Nicht gesehen ist nicht gelöscht“, Prüfungen anhand des Ziel-Dateisystems
- Reihenfolge angepasst: Umbenennungen zuerst, Verzeichnis-Metadaten ganz am Ende (04)

### Runde 7 (2026-12-21) – FFS-Import

- `artsync import ffs <ordner>` umgesetzt; Abschnitt „Stand der Umsetzung“ in 09
