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

### Messungen (2026-12-19)

| Ziel | Einträge | Lauf | Zeit | Einträge/s |
|---|---|---|---|---|
| lokal, generierter Baum (Entwicklungsumgebung, 2 Kerne) | 201 040 | warm | 0,18 s | ~1 100 000 |
| NAS 1 (SMB) | ~55 000 | kalt | 32 s | ~1 700 |
| NAS 1 (SMB) | ~55 000 | warm | 3,3 s | ~16 600 |
| NAS 2 (SMB 3.0, `cache=strict`) | 107 931 | kalt | 36,9 s | ~2 900 |
| NAS 2 | 107 931 | warm, 32 Threads | 13,0 s | ~8 300 |
| NAS 2 | 107 931 | warm, 128 Threads | 17,9 s | ~6 000 |
| NAS 2 | 107 931 | warm, 1 Thread | 15,0 s | ~7 200 |
| NAS 2 | 107 931 | warm, `--cached-stat` | 13,0 s | ~8 300 |
| NAS 2, `find -printf '%s\n'` (1 Thread) | 107 932 | warm | 14,9 s | ~7 200 |

Ergebnis:
- Auf NAS 2 sind artsync und `find` gleich schnell. Mehr Threads helfen kaum, zu viele
  bremsen sogar. Das NAS bearbeitet die Anfragen einer SMB-Verbindung weitgehend
  nacheinander; die Grenze liegt beim Server, nicht im Scanner.
- `--cached-stat` (`AT_STATX_DONT_SYNC`) bringt hier nichts: Die Einzelabfragen kommen
  ohnehin aus dem Cache. Teuer sind die Rundreisen pro Verzeichnis (öffnen, auflisten,
  schließen), etwa 1,5 ms je Verzeichnis. Die Option bleibt für andere Mounts (NFS) erhalten.
- Kalte Läufe sind 3–10× langsamer als warme (Cache auf NAS-Seite).
- Folge: Für NAS-Ziele hilft pro Lauf nur, weniger zu fragen → Fast Mode (siehe 08, Frage 20).
- Threads richten sich nach dem Datenträger (02). Beim ersten echten Einsatz las ein Plan mit
  gut 30 Threads von einer USB-Festplatte (btrfs): nur etwa 60 Lesezugriffe/s, nach 56 min noch
  nicht fertig, und ein gleichzeitiger Lauf wartete 75 s auf das Schreiben. Daher dort 1 Thread;
  die Grenze 32 für NAS folgt aus der Tabelle. Die 1 und die 4 (unbekannt) sind **nicht gemessen**.
- [ ] Messung auf einer Festplatte: 1, 2, 4 und 8 Threads, jeweils kalt; dazu `parallel_copies`
      1 und 2
- Offen: Vergleich mit der Vergleichsphase von FreeFileSync auf demselben Ordner.

## Phase 2 – Vergleich und Plan (Dry-Run)

- [x] Merge-Join, DiffKind/DiffReasons
- [x] mtime-Toleranz, Sommerzeit-Versatz
- [x] Case-Insensitivity-Erkennung des Ziels, `RenameCase` (Quelle hat Vorrang)
- [x] Plan-Erzeugung mit korrekter Reihenfolge
- [x] Zusammenfassung, Platzprüfung
- [x] `artsync plan <job>` (Text + JSON)
- [x] Tests mit temporären Verzeichnissen: Der Plan wird im Test Schritt für Schritt angewendet,
      danach muss Ziel == Quelle gelten (feste Fälle, Zufallsbäume, Ziel mit `casefold`)

Gemessen (2026-12-21, lokal, warm): 2 × 200 000 Einträge scannen, vergleichen und planen in 0,12 s.

Noch nicht enthalten:
- `compare.method = "hash"` folgte in Phase 7.
- Das Wurzelverzeichnis selbst (Rechte, Zeit) wird nicht verglichen.
- Mit echten exFAT- und SMB-Zielen noch nicht ausprobiert.

**Meilenstein:** Dry-Run zeigt korrekt, was passieren würde.

## Phase 3 – Ausführung

- [x] Sicheres Kopieren (Temp + fsync + rename)
- [x] `copy_file_range`, Reflink, Sparse
- [x] Metadaten
- [x] Hardlinks (`behaviour.hardlinks`), mit richtigem Platzbedarf
- [x] Löschen (Standard) / Versionierung als Option / Aufräumen
- [x] Sicherheitsnetz (nicht eingehängte Ziele und Quellen, UUID, leere Quelle, Löschschwelle, Überlappung)
- [x] `artsync run <job>` mit Rückfrage, Fortschritt und Abbruch (Strg+C)
- [x] Pause/Fortsetzen im Terminal, auch bei vollem Ziel; unbeaufsichtigt wird nie gewartet
- [x] Pre-/Post-Hooks (05, vorgezogen aus Phase 4)
- [x] Platzmangel (`ENOSPC`): Pause oder sauberer Abbruch
- [x] Fehler überspringen, Lauf-Status `success`/`warnings`/`failed`/`aborted`, Exit-Codes
- [x] fsync-Modi (`per_file`, `end_of_run`, `off`)
- [ ] Langsame Ziele (05, „Langsame Ziele“), `behaviour.slow_target`:
  - [x] `bounded`: Dirty-Daten per `fdatasync` je Block begrenzen, sequenziell schreiben
  - [x] Messung der echten Schreibrate und Latenz pro Block, Anzeige und Log
  - [x] `smr`: Einbruch-Erkennung (Latenz über Ausgangswert) mit Pausen, Reihenfolge neue vor überschriebenen Dateien
  - [ ] Test auf der SMR-Platte (WD50NDZW): Vergleich `off` / `bounded` / `smr` gegen rsync bzw. FreeFileSync;
        danach die Schwellwerte in `throttle.rs` anpassen
  - [x] `auto`: USB/rotierend über sysfs/udev erkennen, Liste bekannter SMR-Modelle
        (erster Eintrag `WDC WD50NDZW-11BCSS1`), Umschalten auf `smr` bei erkanntem Einbruch
- [x] Property-Tests: zufällige Bäume → nach Lauf Ziel == Quelle
- [x] Tests: Abbruch mitten im Lauf, volles Ziel, fehlende Quelle/Ziel, Löschschwelle,
      Toleranzfälle, Typwechsel

Noch nicht enthalten:
- Die Schwellwerte für langsame Ziele sind ungemessen (siehe oben).
- Mit echten NTFS-, exFAT- und SMB-Zielen noch nicht ausprobiert.

**Meilenstein:** `artsync run <job>` wird für echte Backups eingesetzt.

## Phase 3b – Fast Mode (vorgezogen, Entscheidung 08/20)

- [x] Zustand des Ziels nach jedem erfolgreichen Lauf speichern (eigene Datei,
      pro Job unter `~/.local/state/artsync/state/`)
- [x] Lauf im Fast Mode: nur Quelle scannen, gegen gespeicherten Zustand vergleichen
- [x] Zustand verwerfen bei abgebrochenem/fehlgeschlagenem Lauf oder anderem Ziel-Datenträger (UUID)
- [x] Regelmäßiger voller Kontrollscan (jeder n-te Lauf, einstellbar); Abweichungen im Log
- [ ] Messung: NAS-Ziel und SMR-Platte mit/ohne Fast Mode

Gemessen (2026-12-22, im Arbeitsspeicher, 200 000 Dateien): Zustand 6 MB; `plan` 0,12 s statt
0,13 s. Im RAM bringt der Fast Mode also nichts; der Nutzen auf NAS und USB ist noch zu messen.

**Meilenstein:** Wiederholte Läufe auf NAS- und USB-Ziele lesen das Ziel nicht mehr komplett.

## Phase 4 – Jobs, Logs, Hooks, FFS-Import

- [x] Mehrere Jobs, Gruppen (Ordnerstruktur), Reihenfolge in `group.json`
- [x] `artsync import ffs <ordner>` mit `--dry-run`, `--overwrite` und Bericht auf der Konsole
      (09; vor Phase 3 gezogen, um `plan` mit echten Jobs zu testen)
- [x] Importbericht zusätzlich als Datei speichern (09, Schritt 8)
- [x] Pre-/Post-Hooks (in Phase 3 erledigt), mit Bedingung (`post_success`, `post_error`), auch beim FFS-Import
- [x] Logs: JSONL intern, HTML-Log pro Lauf, Aufbewahrung (`keep_successful`, `keep_days`), Historie
- [x] `artsync jobs`, `artsync list jobs`
- [x] `artsync list jobs`: letzten Lauf aus `history.jsonl` lesen
- [x] `artsync log`, mit `--last` (Probleme) und `--open` (Browser)

## Phase 5 – GUI

- [x] Jobliste nach SyncBack-Vorbild (englische UI)
- [x] Import-Dialog beim ersten Start
- [x] Vergleichsansicht mit Filtern und Overrides
- [x] Fortschritt
- [x] Job-Editor
- [x] Persistenter UI-Zustand

Offen geblieben (siehe 06, „Stand der Umsetzung“): zentrale Strings.

**Meilenstein:** FreeFileSync wird nicht mehr gebraucht.

## Phase 6 – Parallelität und Automatisierung

- [x] Job-Queue mit Limits pro Ziel-Datenträger
- [x] Daemon (systemd-User-Service), GUI als Client
- [x] Zeitpläne
- [x] Start beim Einstecken eines bestimmten Laufwerks (über die Mount-Tabelle)
- [x] Benachrichtigungen, Tray

Noch nicht erprobt: echtes Einstecken eines Laufwerks, Standby, Betrieb als systemd-Unit über mehrere
Tage, das Tray-Symbol in Cinnamon.

## Phase 7 – Extras

- [x] Verifikation der Kopien (`behaviour.verify`, 05)
- [x] Vergleich nach Inhalt (`compare.method = "hash"`, `--contents`, 04)
- [ ] SFTP-/SMB-Ziele direkt
- [x] io_uring-Pfad testen und gegen `copy_file_range` messen
- [ ] ggf. bidirektionaler Sync (widerspricht 01, „Nicht-Ziele“)

### Messung io_uring (2026-12-22)

40 000 Dateien kopieren (Temp-Datei + `rename`), im Arbeitsspeicher (tmpfs), Kernel 7.0, eigenes
Testprogramm mit verketteten Operationen und 64 Dateien je Paket, zwei Läufe:

| Dateigröße | Threads | `copy_file_range` | io_uring |
|---|---|---|---|
| 4 KiB | 1 | 186–187 ms | 251–259 ms |
| 4 KiB | 2 | 109–110 ms | 119–142 ms |
| 4 KiB | 4 | 99–103 ms | 175–179 ms |
| 64 KiB | 1 | 619–621 ms | 691–700 ms |
| 64 KiB | 2 | 355–357 ms | 309–328 ms |
| 64 KiB | 4 | 234–236 ms | 257–266 ms |

Nur in einem von sechs Fällen ist io_uring schneller, um gut 10 %. Dazu bräuchte es `unsafe`-Code, der
im Projekt verboten ist. Deshalb wird es nicht übernommen. Auf echten Datenträgern ist **nicht**
gemessen; dort könnten mehr gleichzeitige Zugriffe auf einer SSD helfen, dafür gibt es aber
`parallel_copies`.

## Phase 8 – Paketierung

- [x] `cargo install --path` (nicht auf crates.io veröffentlicht)
- [x] `.deb` mit `cargo-deb` für Linux Mint/Debian: `packaging/deb.sh`, ein Paket mit allen Programmen,
      Menüeintrag, Symbol und systemd-User-Unit (nicht eingeschaltet, erst mit `artsync-daemon install`)
- [x] Flatpak: Manifest in `packaging/flatpak/`, ohne Dienst (Hinweis: Sandbox braucht Dateisystem-Zugriff `--filesystem=host`, Hooks und `CAP_CHOWN` sind dort eingeschränkt)

Besonderheiten im Flatpak:
- Jedes Verzeichnis in `/` ist dort ein eigener Mount, auch ein leeres `/media`. Das Sicherheitsnetz
  hielte damit jedes Ziel für eingehängt. `Mounts` erkennt solche Durchreichungen daran, dass der
  Pfad im Dateisystem dem Einhängepunkt entspricht, und liest `/run/host/etc/fstab`.
- `--device=all`, weil ohne `/dev/disk` die UUIDs der Datenträger fehlen.
- Jobs, Historie und Logs liegen an denselben Orten wie sonst (`HOST_XDG_*`).

Geprüft: `.deb` mit `lintian` und simulierter Installation, `cargo install`, Kommandozeile in der
Flatpak-Sandbox (fehlender Mount, UUID). **Nicht geprüft:** echte Installation des `.deb`, Bau mit
`flatpak-builder`, Fenster in der Sandbox, Erkennung eines Datenträgers, der erst nach dem Start des
Flatpaks eingehängt wird.

Offen: Veröffentlichung (GitHub-Release, crates.io, Flathub), Bau auf einem älteren System für eine
niedrigere glibc-Anforderung, Lizenztexte der eingebundenen Crates, CI, Manpages.

## Ergänzungen

<!-- Platz für eigene Punkte -->
