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
  einem engen Include können leere Verzeichnisse im Plan auftauchen. Der Planer lässt
  Verzeichnisse weg, die nur durch den Include-Filter leer sind (`EmptyByFilter`).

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
  Optional ignorieren (die Toleranz gilt zusätzlich).
- **Verzeichnis-mtime:** weicht sie ab, wird sie gesetzt (`SetDirTimes`), nichts kopiert.
- **Symlinks:** verglichen wird nur das Link-Ziel (und ggf. der Owner), nicht die mtime.
  Im Ziel wird Symlinks nie gefolgt, auch nicht bei `symlinks = follow`.
- **Rechte/Owner:** Auf Zielen, die sie nicht speichern (FAT, exFAT, SMB ohne POSIX-Erweiterung,
  ntfs-3g), werden sie nicht verglichen; der Plan weist darauf hin (08/23). Bei
  `owner = if_possible` wird der Owner nur mit `CAP_CHOWN` verglichen, `always` vergleicht immer.
- **Groß-/Kleinschreibung:** Ist das Ziel case-insensitive (exFAT, SMB), können zwei
  Quelldateien auf denselben Zielnamen fallen → `Conflict`.
  Unterscheidet sich nur die Schreibweise (`Foto.JPG` ↔ `foto.jpg`), wird das als
  Umbenennung erkannt, nicht als Löschen + Neu. **Die Schreibweise der Quelle hat immer
  Vorrang:** Das Ziel wird auf die Schreibweise der Quelle umbenannt (auf
  case-insensitiven Dateisystemen über einen Zwischennamen, da ein direktes `rename`
  nur der Schreibweise dort nicht immer greift). Inhalt wird nur kopiert, wenn er sich
  ebenfalls unterscheidet. Neue Aktion: `RenameCase`.
  Das gilt auch auf Zielen, die Groß-/Kleinschreibung unterscheiden (08/24), dort aber nur
  bei gleichem Typ und eindeutiger Zuordnung.
  **Erkennung:** Ein vorhandener Eintrag im Ziel wird mit vertauschter Schreibweise
  abgefragt (nur lesend). Gibt es keinen passenden Eintrag, entscheidet der Dateisystemtyp.
- **Vergleich nach Inhalt** (`compare.method = "hash"` oder einmalig `--contents`): nur für Dateien
  gleicher Größe. Beide Seiten werden ganz gelesen und direkt Byte für Byte verglichen. Anders als
  geplant ohne BLAKE3: Ein Hash bräuchte dieselben Lesezugriffe, wäre aber nicht exakt und könnte
  nicht bei der ersten Abweichung aufhören. Er lohnt sich erst, wenn Hashes gespeichert werden.
  - Inhalt gleich, Zeit verschieden: nur die Zeit wird gesetzt (`UpdateMeta`, Grund `TIME`).
  - Inhalt verschieden, Größe **und Zeit** gleich: wird überschrieben (die Quelle gilt), der Plan
    warnt aber (`SameTimeOtherContents`), denn auch die Quelle kann beschädigt sein.
  - In der Quelle nicht lesbar: Fehler, die Kopie im Ziel bleibt, es wird nichts gelöscht.
    Im Ziel nicht lesbar: Meldung, die Datei wird ersetzt.
  - Eine Festplatte: eine Datei nach der anderen; sonst höchstens 8 zugleich.
- **Ungültige Dateinamen auf dem Ziel** (z. B. `:` oder `?` auf exFAT/SMB): `Conflict`.
  Ebenso Symlinks auf FAT/exFAT und Dateien ab 4 GiB auf FAT.

### Nicht gesehen ist nicht gelöscht

Was in der Quelle fehlt, wird im Ziel gelöscht. Deshalb darf „fehlt“ nicht mit „wurde nicht
untersucht“ verwechselt werden. Folgendes bleibt im Ziel liegen (`Skip` mit Grund):

- Einträge, deren Gegenstück in der Quelle nicht lesbar war oder auf einem nicht betretenen
  Dateisystem liegt; umgekehrt wird nichts in nicht lesbare Zielverzeichnisse kopiert.
- Ausgeschlossene Einträge. Größenfilter richten sich nach der Datei in der Quelle: Wächst
  sie über die Grenze, bleibt die alte Fassung im Ziel; nur wenn es sie in der Quelle nicht
  gibt, zählt die Größe im Ziel.
- Verzeichnisse, in denen etwas davon liegt (`NotEmpty`).
- Der Versionsordner im Ziel, auch wenn die Versionierung gerade ausgeschaltet ist.

Liegt ein solcher Eintrag einem Eintrag der Quelle im Weg, ist das ein `Conflict`.

## Plan-Reihenfolge

1. Umbenennungen der Schreibweise (`RenameCase`, Verzeichnisse vor ihrem Inhalt),
   danach Typkonflikte auflösen (blockierende Einträge im Ziel entfernen, bottom-up).
   Alle folgenden Schritte verwenden bereits die Schreibweise der Quelle.
2. Verzeichnisse anlegen (top-down)
3. Dateien kopieren / überschreiben (große Dateien optional zuerst oder zuletzt)
4. Symlinks anlegen
5. Metadaten von Dateien aktualisieren
6. Hardlinks anlegen (`HardLink`)
7. Dateien löschen
8. Verzeichnisse löschen (bottom-up)
9. Metadaten und mtimes von Verzeichnissen setzen (bottom-up, ganz zum Schluss: jede
   Änderung am Inhalt ändert die mtime, und die endgültigen Rechte könnten Änderungen verbieten)

Bei `slow_target = smr` stehen neue Dateien vor überschriebenen.

### Hardlinks

- `hardlinks = true`: Der erste Name einer Datei wird kopiert, jeder weitere verlinkt. Der
  Platzbedarf zählt sie nur einmal. Getrennte Kopien im Ziel werden zu Links.
- Kann das Ziel keine Hardlinks (FAT, exFAT, CIFS mit `noserverino`), wird jede Datei einzeln
  kopiert; der Plan weist darauf hin.
- Unabhängig von der Einstellung: Hat eine Datei im Ziel weitere Namen, wird sie ersetzt und nie
  an Ort und Stelle geändert, auch wenn nur Rechte oder Zeit abweichen. Ausnahme: Alle Namen
  gehören zur selben Gruppe und werden gemeinsam geändert. Platz wird erst mit dem letzten Namen frei.

## Prüfungen vor der Ausführung

- Freier Platz auf dem Ziel (`statvfs`) ≥ Platzbedarf + Reserve
  (bei Versionierung zählen überschriebene Dateien nicht als frei werdend)
  - Platzbedarf = höchster Stand während des Laufs, nicht die Differenz am Ende: Gelöscht
    wird erst nach dem Kopieren, und eine überschriebene Datei liegt kurz doppelt vor.
  - Reserve: 1 % des Dateisystems, höchstens 1 GiB (08/22)
- Sicherheitsregeln (siehe [05](05-ausfuehrung-und-sicherheit.md))
- Die Platzprüfung vorab ist nur eine Schätzung (andere Prozesse schreiben ggf. mit,
  Dateisystem-Overhead, btrfs-Kompression). Wird der Platz während des Laufs knapp,
  greift die Behandlung aus 05, Abschnitt „Platzmangel während des Laufs“.

## Ausgabe

- CLI: farbige Liste + Zusammenfassung, optional JSON (`artsync plan <job>`, `--summary`, `--all`, `--json`)
  - Exit-Code 1 bei Scan-Fehlern, Konflikten oder ernsten Warnungen (Quelle leer, zu viele
    Löschungen, zu wenig Platz, nicht eingehängt), sonst 0; 2 = Abbruch (z. B. Quelle fehlt)
- GUI: Tabelle/Baum (siehe [06](06-gui.md))

## Ergänzungen

<!-- Platz für eigene Punkte -->
