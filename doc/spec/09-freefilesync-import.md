# 09 – Import aus FreeFileSync

## Ziel

artsync übernimmt die bestehenden FreeFileSync-Jobs, damit beim Umstieg nichts neu
eingerichtet werden muss. Der Import läuft beim ersten Start der GUI (Angebot) und jederzeit
über *Import…* bzw. `artsync import ffs <ordner>`.

## Ausgangslage

- Die FFS-Jobs liegen in einer Ordnerstruktur: **Ordner = Aufgabengruppe**,
  **jede Datei = ein Job** im XML-Format von FreeFileSync.
- FFS kennt zwei Dateitypen mit nahezu gleichem Inhalt:
  - `.ffs_batch` (`<FreeFileSync XmlType="BATCH" …>`): für unbeaufsichtigte Läufe
  - `.ffs_gui` (`<FreeFileSync XmlType="GUI" …>`): für die GUI
  Beide werden importiert. Gibt es beide zum selben Job, gewinnt `.ffs_batch`, und der
  Importbericht weist darauf hin.
- Das Attribut `XmlFormat` (Formatversion) unterscheidet sich je nach FFS-Version und wird
  im Bericht mit ausgegeben. Getestet wird gegen echte FFS-Dateien (neutralisiert in `tests/fixtures/ffs-sample/`).

## Ergebnis

```
tests/fixtures/ffs-sample/                 ~/.config/artsync/jobs/
├── Disk-Backup/                           ├── Disk-Backup/
│   ├── Disk-ai.ffs_gui             ──▶    │   ├── Disk-ai.json
│   └── Disk-games.ffs_gui          ──▶    │   └── Disk-games.json
├── NAS-Backup/                            ├── NAS-Backup/
│   └── NAS-development.ffs_gui     ──▶    │   └── NAS-development.json
└── USB-Backup/                            └── USB-Backup/
    ├── USB-games.ffs_gui           ──▶        ├── USB-games.json
    └── USB-photos.ffs_gui          ──▶        └── USB-photos.json
```

Jede erzeugte Job-Datei bekommt `"imported_from": "<Pfad zur FFS-Datei>"`.

## Abbildung der Felder

Die XML-Elemente unten stammen aus echten `.ffs_batch`/`.ffs_gui`-Dateien. In anderen
Dateien kann es weitere geben. Unbekannte Elemente werden im Bericht aufgelistet und
nicht stillschweigend verworfen.

| FFS (XML) | Werte in FFS | artsync | Bemerkung |
|---|---|---|---|
| `FolderPairs/Pair/Left` | Pfad | `source` | |
| `FolderPairs/Pair/Right` | Pfad | `target` | |
| mehrere `Pair` | | ein Job je Paar, in Untergruppe | siehe 08, Frage 15 |
| `Compare/Variant` | `TimeAndSize` · `Size` · `Content` | `size_mtime` · `size_only` · `hash` | |
| `Compare/IgnoreTimeShift` | leer oder z. B. `1` | `ignore_time_shift_hours` | leeres Element = kein Versatz |
| `Compare/Symlinks` | `Exclude` · `Direct` · `Follow` | `skip` · `copy_link` · `follow` | |
| `Synchronize/Differences` | Attribute `LeftOnly`, `LeftNewer`, `RightNewer`, `RightOnly` | Modus wird daraus abgeleitet | **alle vier = `right` → Mirror**; siehe „Befunde“ |
| `Synchronize/Variant` | `Mirror` · `TwoWay` · `Update` · `Custom` | nur `Mirror` direkt | nur in älteren Formaten; in XmlFormat 23 nicht vorhanden |
| `Synchronize/DeletionPolicy` | `Permanent` · `RecycleBin` · `Versioning` | `delete` · `delete` · `versioned` | `RecycleBin` → `delete` gemäß Entscheidung 08/12 (Standard: nicht aufheben); Hinweis im Bericht |
| `Synchronize/VersioningFolder` | Pfad, `Style` | `version_dir` (separater Pfad) | |
| `Filter/Include/Item` | FFS-Muster | `filter.include` | unverändert, `filter.syntax = "ffs"` |
| `Filter/Exclude/Item` | FFS-Muster | `filter.exclude` | unverändert, `filter.syntax = "ffs"` |
| `Filter/SizeMin`, `SizeMax` | Zahl + `Unit` | `filter.size_min/max` | neues Feld |
| `Filter/TimeSpan` | Zahl + `Type` | `filter.time_span` | neues Feld, ggf. später |
| lokaler Filter am `Pair` | | wird mit globalem Filter zusammengeführt | |
| `Errors` (`Ignore`, `Retry`, `Delay`) | z. B. `false`, `0`, `5` | `behaviour.retry`, `retry_delay_s` | `Ignore="false"` heißt in FFS: bei Fehler nachfragen. artsync fragt nie, sondern überspringt (05). Hinweis im Bericht |
| `PostSyncCommand` leer | nur `Condition` | kein Hook | |
| `PostSyncCommand` | Befehl, `Condition` | `hooks.post`, `post_success`, `post_error` | je nach Bedingung |
| `Notes` | Text (oft leer) | `notes` | neues Feld |
| `GridViewType` | `Action` · `Difference` | Startansicht der Vergleichsansicht in `ui-state.json` | gehört nicht in den Job |
| `LogFolder` | Pfad (oft leer) | ignoriert | artsync hat eigene Logs |
| `EmailNotification` | `Condition` | ignoriert | |
| Jobname | Dateiname ohne Endung | `name` | |

### Filter: FFS-Syntax nativ unterstützen statt umwandeln

Die Beispieldateien zeigen, dass eine Umwandlung in Globs fehleranfällig wäre. In FFS überspannt
`*` auch Verzeichnistrenner, und es gibt implizite Regeln (s. u.). Eine Übersetzung nach
`globset` würde sich in Randfällen anders verhalten, und das fällt beim Backup erst auf,
wenn etwas fehlt.

**Vorschlag:** Der Matcher kennt zwei Syntaxen, `filter.syntax = "glob" | "ffs"`.
Importierte Jobs behalten ihre Muster unverändert mit `"ffs"`, neue Jobs nutzen `"glob"`.
Im Job-Editor kann man umstellen, mit Vorschau, welche Pfade sich dadurch ändern.

FFS-Regeln, wie der Matcher sie umsetzen muss (aus dem FFS-Handbuch; **an echten
Verzeichnisbäumen gegen FFS gegenprüfen**):

| Regel | Beispiel aus den Beispieldateien | Wirkung |
|---|---|---|
| Abgleich gegen den Pfad relativ zur Wurzel, mit führendem Trenner | `#recycle` | trifft `/#recycle` (nur direkt unter der Wurzel) |
| `*` = beliebig viele Zeichen **einschließlich** `/` | `*.obj` | trifft `*.obj` in jeder Tiefe |
| | `*/Release` | trifft `Release` (Datei oder Ordner) in jeder Tiefe unterhalb der Wurzel |
| `?` = genau ein Zeichen | | |
| abschließender Trenner = nur Verzeichnisse | `*/.Trash-*/` | trifft Ordner `.Trash-1000` usw. |
| trifft ein Muster einen Ordner, gilt es für den ganzen Inhalt | `*/node_modules` | Ordner wird gar nicht betreten |
| Groß-/Kleinschreibung egal | `$RECYCLE.BIN` | trifft auch `$Recycle.Bin` |
| `\` und `/` gleichwertig | | Windows-Dateien laufen ebenso |

Zu prüfen:
- Trifft `*/.Trash-*/` auch einen `.Trash-1000` **direkt in der Wurzel**? Wörtlich genommen
  verlangt das Muster mindestens eine Ebene davor. Laut FFS-Doku matcht `*\` am Anfang auch
  die Wurzel selbst. Das muss ein Testfall klären.
- Der Unterschied zwischen `#recycle` (nur Wurzel) und `*/#recycle/` (überall) ist in
  `USB-photos` beides vorhanden. Wahrscheinlich gewollt, beide Fälle kommen in die Tests.

### Nicht direkt übernehmbar

| Fall | Behandlung |
|---|---|
| `Differences`/`Variant` ergibt nicht Mirror (TwoWay, Update, eigene Regeln) | Job wird angelegt, aber deaktiviert, mit Warnung (siehe 08, Frage 16) |
| `DeletionPolicy = RecycleBin` | FFS nutzt unter Linux den Papierkorb des Ziellaufwerks (`.Trash-<uid>`, deshalb die Excludes). artsync bildet das auf `delete` ab (Entscheidung 08/12), mit Hinweis im Bericht: „FFS hat Gelöschtes in den Papierkorb verschoben, artsync löscht direkt; Versionierung kann pro Job eingeschaltet werden“. Die vorhandenen `.Trash-*`-Ordner bleiben ausgeschlossen und werden nicht angefasst. Sie können noch Platz belegen, den man von Hand freigeben kann |
| Pfade mit Makros (`%VAR%`, `%username%` …) | Makros auflösen, wenn bekannt, sonst Warnung |
| Nicht-lokale Pfade (`sftp://`, `ftp://`, `mtp:`, `gdrive:`) | nicht unterstützt, Job deaktiviert, Warnung |
| Erkennung verschobener Dateien (`DetectMovedFiles`) | wird ignoriert, Hinweis |
| E-Mail-Benachrichtigung, Log-Optionen | ignoriert, Hinweis |

## Befunde aus den Beispieldateien (2026-12-19)

5 Dateien in 3 Gruppen (neutralisiert in `tests/fixtures/ffs-sample/`; echte Dateien können lokal in `tests/fixtures/ffs/` liegen, das ist von git ausgenommen):

| Befund | Folge für den Import |
|---|---|
| alle `.ffs_gui`, keine `.ffs_batch`, alle `XmlFormat="23"` | XmlFormat 23 ist das Referenzformat. Ältere Formate (mit `Variant`) nur tolerant mitlesen |
| kein `<Synchronize><Variant>`, stattdessen `<Differences LeftOnly LeftNewer RightNewer RightOnly>`, überall alles `right` | Mirror-Erkennung über `Differences` |
| je Datei genau ein `Pair` | Frage 15 (mehrere Paare) ist für den vorhandenen Bestand nicht relevant, bleibt aber für Robustheit |
| `DeletionPolicy`: 4× `RecycleBin`, 1× `Permanent` (NAS-development) | → alle `delete` (08/12), bei den vier mit Hinweis |
| `Compare`: überall `TimeAndSize`, `Symlinks=Exclude`, `IgnoreTimeShift` leer | → `size_mtime`, `symlinks = skip`, kein Versatz |
| keine lokalen Filter, `SizeMin/SizeMax/TimeSpan` alle `None` | einfache Abbildung |
| Ziele: Wechselplatte unter `/media/…`, zweite interne Platte, NAS-Mount unter `/mnt/…` | UUID-/Mount-Prüfung beim ersten Compare besonders wichtig; NAS-Mount als Netzwerkziel → Sicherheitsregel „Ziel gemountet“ |
| Gruppen- und Jobnamen tragen das Ziel-Laufwerk im Namen (`USB-…`, `Disk-…`, `NAS-…`) | später möglich: Gruppe ↔ Ziel-Datenträger verknüpfen, Gruppe nur anbieten, wenn die Platte da ist |

Die erwarteten Import-Ergebnisse liegen als Golden-Files in
`tests/fixtures/ffs-expected/<Gruppe>/<Job>.json`.

## Ablauf

1. Ordner wählen (GUI) bzw. angeben (CLI).
2. Rekursiv `*.ffs_batch` und `*.ffs_gui` suchen.
3. Jede Datei mit `roxmltree` parsen (tolerant; unbekannte Elemente und Attribute werden gemeldet).
4. In artsync-Jobs umwandeln, Warnungen sammeln.
5. **Vorschau** (GUI-Tabelle bzw. `--dry-run`): Gruppe, Job, Quelle → Ziel, Status
   (ok / Warnung / nicht übernehmbar), Details der Warnungen.
6. Benutzer bestätigt, optional einzelne Jobs abwählen.
7. JSON-Dateien schreiben. Existiert ein Job schon: fragen (überschreiben/überspringen/umbenennen).
8. Importbericht speichern (`~/.local/state/artsync/import-<datum>.log`).

**Für importierte Jobs fehlt die Ziel-UUID** (FFS speichert sie nicht). Sie wird beim ersten
Compare ermittelt und nach Bestätigung im Job gespeichert. Bis dahin gilt die
Sicherheitsprüfung „Ziel ist Mountpoint/erwartetes Gerät“ nur eingeschränkt, und darauf
wird hingewiesen.

## Stand der Umsetzung (2026-12-21)

`artsync import ffs <ordner> [--dir <jobs>] [--dry-run] [--overwrite]`, Crate `artsync-import-ffs`.
Wo dieses Dokument Spielraum lässt oder das Job-Modell nicht reicht, gilt:

| Fall | Verhalten |
|---|---|
| Job existiert schon und ist anders | bleibt unverändert (`kept`); ersetzen nur mit `--overwrite` |
| Mehrere Paare | Untergruppe mit dem Dateinamen, Jobs `<Datei>-1`, `<Datei>-2`, … |
| Kein Spiegel | deaktiviert; löscht FFS überzählige Dateien nicht, zusätzlich `delete.mode = "never"` |
| Unbekannter Wert bei Vergleich, Symlinks, Löschen oder Größe | deaktiviert mit Warnung |
| Nicht-lokaler oder leerer Pfad, Quelle und Ziel überlappen | nicht importiert (ein solcher Job wäre ungültig), im Bericht als `FAILED` |
| Unbekanntes Makro, z. B. `%Date%` | deaktiviert; bekannte werden mit dem aktuellen Wert ersetzt, mit Hinweis |
| Filter in Datei **und** Paar | Ausschlüsse vereinigt, engere Größengrenze; schränken beide den Include ein: deaktiviert |
| `TimeSpan` | nicht unterstützt: deaktiviert |
| `SizeMin`/`SizeMax` in KB/MB | mit 1024 umgerechnet, Warnung mit dem Ergebnis (**Umrechnung in FFS unter Linux noch prüfen**) |
| `Versioning` | `version_overwritten = true`; ohne `MaxAge` oder mit Anzahl-Grenzen `keep_days = 36500` (praktisch unbegrenzt) |
| `PostSyncCommand` mit Bedingung `Success`/`Errors` | `hooks.post_success` bzw. `hooks.post_error`; andere Bedingungen: Warnung mit dem Befehl. Dass FFS Warnungen als Erfolg und einen Abbruch als Fehler zählt, ist **nicht nachgeprüft** |
| Datei oder Ordner versteckt oder mit Namen `group` | nicht importiert, artsync würde den Job nicht finden |

Der Bericht liegt danach auch in `~/.local/state/artsync/import-<datum>.log` (nicht bei `--dry-run`).

Noch offen: einzelne Jobs abwählen (GUI), Abgleich des
Filters mit echtem FFS (unten).

## Tests

- Echte FFS-Dateien als Testfälle (anonymisiert) in `tests/fixtures/ffs/`
- Golden-Tests: XML → erwartetes JSON
- FFS-Matcher: Regeltabelle oben als Unit-Tests
- Vergleich mit echtem FFS: Beispielbaum mit Fallen (Trash in der Wurzel und tiefer,
  `Release` als Datei und als Ordner, Groß-/Kleinschreibung) mit FFS vergleichen lassen,
  dessen Auswahl exportieren und als Erwartung für den artsync-Matcher verwenden

## Ergänzungen

<!-- Platz für eigene Punkte -->
