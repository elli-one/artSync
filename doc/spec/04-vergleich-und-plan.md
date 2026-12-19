# 04 – Scan, Vergleich und Plan

## Scan

- Quelle und Ziel werden parallel gescannt.
- Filter greifen schon beim Walk (ausgeschlossene Verzeichnisse werden gar nicht betreten).
- `one_filesystem`: Verzeichnisse mit anderem `st_dev` als die Wurzel werden nicht betreten.
- Fehler (Rechte, Datei während des Scans verschwunden) führen nicht zum Abbruch, sondern
  werden gesammelt und später angezeigt.
- Ausgeschlossene Einträge im Ziel werden **nicht** gelöscht (Standard), optional einstellbar.
- Ergebnis sortiert nach `rel_path`, **komponentenweise** (Ordnung von `std::path::Path`:
  `a`, `a/b`, `a-b`), damit der Vergleich ein linearer Merge-Join ist. Achtung: Das ist nicht
  die reine Byte-Reihenfolge des ganzen Pfads (dort käme `a-b` vor `a/b`). Der Merge-Join
  muss dieselbe Ordnung verwenden.
- Include-Filter gelten für Dateien (die Datei selbst oder ein Elternordner muss passen).
  Verzeichnisse werden immer betreten, solange sie nicht ausgeschlossen sind. Folge: Bei
  einem engen Include können leere Verzeichnisse im Plan auftauchen. Der Planer soll leere
  Verzeichnisse, die nur durch den Include-Filter leer sind, später weglassen.

**Ziel:** 1 Mio. Dateien auf NVMe in wenigen Sekunden. Benchmark gegen FreeFileSync.

## Vergleichsregeln

| Fall | Ergebnis |
|---|---|
| nur in Quelle | `OnlySource` → `CopyNew` / `CreateDir` |
| nur im Ziel | `OnlyTarget` → `DeleteFile` / `DeleteDir` (bzw. versioniert) |
| Größe unterschiedlich | `Differs(SIZE)` → `Overwrite` |
| mtime außerhalb Toleranz | `Differs(MTIME)` → `Overwrite` |
| nur Rechte/Owner/xattr anders | `UpdateMeta` |
| Datei ↔ Verzeichnis | `TypeMismatch` → Ziel löschen, neu anlegen (oder `Conflict`) |
| Symlink-Ziel anders | `Differs(LINK_TARGET)` → Link neu anlegen |
| Ziel neuer als Quelle | Standard: trotzdem überschreiben (Spiegel!), optional `Conflict` |

### Besonderheiten

- **mtime-Toleranz:** FAT/exFAT speichert nur in 2-s-Schritten; SMB/NTFS-Mounts runden
  teilweise. Toleranz pro Job einstellbar.
- **Sommerzeit-Versatz:** auf FAT-Zielen liegen mtimes manchmal um genau ±3600 s daneben.
  Optional ignorieren.
- **Groß-/Kleinschreibung:** Ist das Ziel case-insensitive (exFAT, SMB), können zwei
  Quelldateien auf denselben Zielnamen fallen → `Conflict`.
  Unterscheidet sich nur die Schreibweise (`Foto.JPG` ↔ `foto.jpg`), wird das als
  Umbenennung erkannt, nicht als Löschen + Neu. **Die Schreibweise der Quelle hat immer
  Vorrang:** Das Ziel wird auf die Schreibweise der Quelle umbenannt (auf
  case-insensitiven Dateisystemen über einen Zwischennamen, da ein direktes `rename`
  nur der Schreibweise dort nicht immer greift). Inhalt wird nur kopiert, wenn er sich
  ebenfalls unterscheidet. Neue Aktion: `RenameCase`.
- **Hash-Vergleich:** optional (BLAKE3), nur für Kandidaten mit gleicher Größe, sonst zu teuer.
- **Ungültige Dateinamen auf dem Ziel** (z. B. `:` oder `?` auf exFAT/SMB): als Fehler
  im Plan markieren.

## Plan-Reihenfolge

1. Typkonflikte auflösen (blockierende Einträge im Ziel entfernen)
   und Umbenennungen der Schreibweise (`RenameCase`, Verzeichnisse vor ihrem Inhalt)
2. Verzeichnisse anlegen (top-down)
3. Dateien kopieren / überschreiben (große Dateien optional zuerst oder zuletzt)
4. Symlinks anlegen
5. Metadaten aktualisieren
6. Dateien löschen
7. Verzeichnisse löschen (bottom-up)
8. Verzeichnis-mtimes setzen (bottom-up, ganz zum Schluss)

## Prüfungen vor der Ausführung

- Freier Platz auf dem Ziel (`statvfs`) ≥ Platzbedarf + Reserve
  (bei Versionierung zählen überschriebene Dateien nicht als frei werdend)
- Sicherheitsregeln (siehe [05](05-ausfuehrung-und-sicherheit.md))
- Die Platzprüfung vorab ist nur eine Schätzung (andere Prozesse schreiben ggf. mit,
  Dateisystem-Overhead, btrfs-Kompression). Wird der Platz während des Laufs knapp,
  greift die Behandlung aus 05, Abschnitt „Platzmangel während des Laufs“.

## Ausgabe

- CLI: farbige Liste + Zusammenfassung, optional JSON
- GUI: Tabelle/Baum (siehe [06](06-gui.md))

## Ergänzungen

<!-- Platz für eigene Punkte -->
