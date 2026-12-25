# 05 – Ausführung und Sicherheit

## Stand der Umsetzung (Phase 3)

`artsync run <job>` zeigt Quelle, Ziel, Löschungen und Zusammenfassung, fragt nach und führt
den Plan aus (`artsync-core`: `exec`, `safety`, `mounts`, `versions`, `history`). Was von diesem
Dokument noch fehlt, steht in 07. Festlegungen, die über die Abschnitte unten hinausgehen:

- **Nicht eingehängt:** Liegt ein Pfad unter einem Mountpoint aus `/etc/fstab` oder unter
  `/mnt`, `/media`, `/run/media`, ohne dass dort ein Datenträger eingehängt ist, startet der
  Lauf nicht. Für das Ziel gibt es keine Option dagegen, nur die Angabe von `target_device`.
  Für die Quelle: `--allow-unmounted-source`.
- **Datenträger merken:** Jeder Lauf speichert die UUID (bzw. die Freigabe) von Quelle und Ziel
  in der Historie. Weicht sie beim nächsten Lauf ab, startet er nur mit `--allow-changed-device`.
- **Leere Quelle:** Enthält die Quelle nur Verzeichnisse und würden Einträge gelöscht, gilt sie
  auch als leer, unabhängig von `abort_if_source_empty`.
- **Verschwindet etwas während des Laufs:** Quelle und Ziel werden einmal geöffnet; alles läuft
  relativ dazu. Wird etwas ausgehängt, landet nichts auf der Systemplatte. Symlinks im Ziel wird
  nie gefolgt. Unmittelbar vor jedem Löschen wird geprüft, dass der Eintrag in der Quelle fehlt.
- **Löschen nach Fehlern:** entfällt (08/26). Ein Eintrag anderen Typs macht nur Platz, wenn
  sein Ersatz lesbar ist.
- **Datei ändert sich beim Kopieren:** Warnung; sie bekommt eine falsche Zeit, damit der
  nächste Lauf sie sicher erneut kopiert.
- **Netzlaufwerke:** Dateien ab 8 MiB werden sofort per `fsync` geschrieben, weil Schreibfehler
  dort sonst erst am Ende auffallen und keiner Datei zuzuordnen sind (außer bei `fsync = off`).
- **Versionsordner:** `<version_dir>/<JJJJ-MM-TT_hhmmss>-<Nanosekunden>/<rel_path>`, bei einem
  absoluten Pfad mit dem Namen des Jobs davor. `keep_days = 0` hebt alles auf.
- **Abbruch:** Strg+C verwirft die laufende Datei, das zweite Strg+C beendet sofort.
- **Pause:** `p` + Enter hält den Lauf im Terminal an, Enter setzt ihn fort. Nach einer Pause
  wird vor dem Löschen erneut geprüft, ob die Quelle noch da ist.
- **Hardlinks:** werden wie Dateien unter einem temporären Namen angelegt und umbenannt. Lehnt das
  Ziel den Link ab, wird stattdessen kopiert (eine Warnung pro Lauf).
- **Historie:** Läufe, die nicht gestartet sind, werden nicht eingetragen.

## Kopieren

1. In eine Temp-Datei im Zielverzeichnis schreiben (`.artsync-tmp-<random>`).
2. Daten übertragen:
   - gleiches Dateisystem + btrfs/XFS: optional Reflink (`ioctl FICLONE`)
   - sonst `copy_file_range` (im Kernel, kein Umweg über den Userspace)
   - Fallback: read/write mit großem Puffer (z. B. 1–4 MiB)
   - Sparse-Dateien erkennen (`SEEK_DATA`/`SEEK_HOLE`)
3. Metadaten auf der Temp-Datei setzen (Rechte, Owner, xattrs).
4. `fsync` der Datei, wenn `fsync = per_file` (siehe Abschnitt „fsync“).
5. Atomar per `rename` an den Zielnamen.
6. mtime setzen (nach dem rename, damit sie sicher stimmt).
7. Optional (`behaviour.verify`): Verifikation. Geschieht schon **vor** Schritt 3 bis 6 an der
   Temp-Datei: `fsync`, Cache der Datei verwerfen (`POSIX_FADV_DONTNEED`), zurücklesen und direkt mit
   der Quelle vergleichen. Eine schlechte Kopie wird verworfen, die alte Datei im Ziel bleibt;
   das zählt als Fehler (mit `retry`), also wird auch nichts gelöscht. Hat sich die Quelle
   währenddessen geändert, gilt das wie sonst als Warnung. Nicht verifiziert werden Dateien, die
   beim Versionieren auf ein anderes Dateisystem verschoben werden.

Bei Abbruch oder Absturz bleiben höchstens Temp-Dateien liegen. Diese werden beim nächsten
Lauf erkannt und entfernt.

## Metadaten

| Was | Umsetzung | Hinweis |
|---|---|---|
| mtime/atime | `utimensat` / `filetime` | auf Symlinks mit `AT_SYMLINK_NOFOLLOW` |
| Rechte | `fchmod` | |
| Owner | `fchown` | `owner = if_possible`: wird versucht; ohne Berechtigung (kein root, kein `CAP_CHOWN`) still übersprungen, einmalig pro Lauf als Hinweis im Log |
| xattrs | `xattr`-Crate | nicht jedes Ziel-FS unterstützt sie |
| ACLs | über xattr `system.posix_acl_*` | |
| Hardlinks | Map `(dev, ino) → erster Zielpfad`, dann `link()` | optional |

Fehler beim Setzen von Metadaten führen zu einer Warnung (nicht zum Fehlerstatus), außer
`owner = always`.

## fsync

Hintergrund: Linux schreibt Daten zunächst nur in den Cache im RAM. Auf der Platte landen
sie erst Sekunden später. `fsync` erzwingt das Schreiben sofort. Ohne fsync kann bei
Stromausfall oder beim Abziehen der USB-Platte ein Teil der zuletzt „kopierten“ Dateien
fehlen oder leer sein, obwohl artsync sie als fertig gemeldet hat.

| Option | Verhalten | Kosten |
|---|---|---|
| `per_file` | nach jeder Datei `fsync`, dann `rename` | am sichersten, bei vielen kleinen Dateien auf USB-HDD deutlich langsamer |
| `end_of_run` | einmal am Ende `syncfs` auf das Ziel-Dateisystem | schnell; Lauf gilt erst nach dem `syncfs` als erfolgreich |
| `off` | kein explizites Sync | am schnellsten, nur für unkritische Ziele |

Standard: `end_of_run`. artsync meldet „fertig“ erst nach dem `syncfs`. Danach kann die
Platte gefahrlos ausgehängt werden.

## Fehlerbehandlung

**Entschieden:** Fehler unterbrechen den Lauf nie. Der betroffene Eintrag wird
übersprungen, im Log mit Pfad, Aktion und Fehlertext vermerkt, und der Lauf bekommt am
Ende den Status **„fehlgeschlagen“** (Exit-Code ≠ 0, in der Jobliste rot).

| Lauf-Status | Bedeutung | Exit-Code |
|---|---|---|
| `success` | alles erledigt | 0 |
| `warnings` | erledigt, aber Hinweise (z. B. Metadaten nicht setzbar) | 1 |
| `failed` | mindestens ein Eintrag konnte nicht verarbeitet werden | 2 |
| `aborted` | durch Benutzer oder Sicherheitsregel abgebrochen | 3 |

Ausnahmen, die den ganzen Lauf sofort stoppen: Sicherheitsregeln (unten), Ziel-Datenträger
verschwindet, Platzmangel (siehe nächster Abschnitt).

## Platzmangel während des Laufs

Tritt beim Schreiben `ENOSPC` (oder `EDQUOT`) auf:

1. Die betroffene Temp-Datei wird verworfen, das Ziel bleibt konsistent.
2. **Im Terminal** (`on_target_full = pause`): Der Lauf pausiert und nennt freien und benötigten
   Platz. Enter versucht es erneut, Strg+C bricht ab (Status `aborted`).
   **Mit GUI:** Der Job geht in den Zustand **Paused (target full)**.
   Die GUI zeigt freien und benötigten Platz und bietet:
   - **Continue**: erneut versuchen (nachdem der Benutzer Platz geschaffen hat),
   - **Abort**: Lauf abbrechen (Status `aborted`).
   Andere Jobs laufen weiter, sofern sie nicht auf denselben Datenträger schreiben.
3. **Unbeaufsichtigt** (`--yes`, kein Terminal, Zeitplan): kein Warten auf Benutzer. Lauf wird sauber abgebrochen,
   Status `aborted`, Grund im Log. Mit Dienst: Desktop-Benachrichtigung. Der nächste Lauf erledigt
   den Rest.

Damit ist Pause/Fortsetzen ein Kernbestandteil des Executors (nicht erst „später“).

## Löschen und Versionierung

Hintergrund: Beim Spiegeln werden Dateien im Ziel gelöscht (weil sie in der Quelle fehlen)
oder überschrieben (weil sie sich geändert haben). Hat man in der Quelle versehentlich
etwas gelöscht oder kaputt gemacht, wäre es nach dem nächsten Lauf auch im Backup weg.
Versionierung hebt die alte Fassung eine Zeit lang auf, wie SafeDelete bei SyncBack.

- `delete`: direkt löschen (**Standard**, entschieden in 08/12 wegen Platzbedarf)
- `versioned`: in einen Versionsordner verschieben statt löschen (Option)
- `never`: überzählige Dateien bleiben liegen
- Mit `version_overwritten = true` wird auch die alte Fassung einer überschriebenen
  Datei dorthin verschoben.
- Aufräumen nach `keep_days` und/oder `keep_versions`.

### Wo liegt der Versionsordner?

| Variante | Beispiel | Pro | Contra |
|---|---|---|---|
| **im Ziel** (Standard) | `<ziel>/.artsync-versions/2026-12-19_1530/<rel_path>` | Verschieben ist ein `rename` → sofort, kein zusätzlicher Platz, keine Kopie | braucht Platz auf dem Ziel; wird beim Wiederherstellen leicht übersehen |
| separater Pfad | `/media/user/archive/versions/...` | Ziel bleibt „sauber“ 1:1 | liegt meist auf anderem Datenträger → echte Kopie, langsam, zusätzlicher Platz |

Wenn Versionierung eingeschaltet ist: Ordner im Ziel, separater Pfad als Option.
Der Versionsordner ist immer vom Scan ausgeschlossen.

Da standardmäßig nichts aufgehoben wird, gibt es kein Netz für versehentlich in der Quelle
gelöschte Dateien. Umso wichtiger sind die Löschschwelle (`max_delete_percent`) und die
Vorschau vor dem Lauf (siehe Sicherheitsnetz). Die Vergleichsansicht zeigt die Zahl der
Löschungen deshalb immer im Kopf an.

## Sicherheitsnetz

Beim Spiegeln ist das der wichtigste Teil. Im schlimmsten Fall löscht ein Spiegel das Backup.

| Regel | Zweck |
|---|---|
| Ziel-Datenträger per FS-UUID prüfen | nicht in einen leeren Mountpoint auf der Systemplatte schreiben |
| Ziel muss Mountpoint bzw. auf erwartetem `st_dev` liegen | wie oben |
| Quelle leer oder nicht vorhanden → Abbruch | z. B. Quelle ist ein nicht gemountetes NAS-Share |
| Löschanteil > `max_delete_percent` → Bestätigung | Fehlkonfiguration fällt auf |
| Quelle und Ziel überlappen → Abbruch | Ziel liegt in Quelle oder umgekehrt |
| Marker-Datei im Ziel (`.artsync-target`) | optional: Ziel muss explizit als artsync-Ziel markiert sein |
| Dry-Run ist Standard in der CLI | `run` erfordert `--yes` oder Bestätigung |

## Hooks

Entschieden in 08/28–30.

1. `run` zeigt alle Befehle (Steuerzeichen maskiert) und fragt, ob sie ausgeführt werden sollen.
   `--yes` reicht nicht, zusätzlich ist `--allow-hooks` nötig. `--no-hooks` führt den Job ohne sie
   aus. `plan` zeigt sie nur.
2. `pre` läuft **vor dem Scan**. Scan, Plan, alle Sicherheitsprüfungen und die Bestätigung des
   Plans folgen danach, sehen also ein- oder ausgehängte Laufwerke im neuen Zustand. Scheitert ein
   Befehl, entfallen die übrigen und der Lauf startet nicht.
3. `post` läuft **immer**, sobald `pre` an der Reihe war: auch nach Fehlern, Abbruch oder wenn der
   Lauf nicht startet. Alle Befehle werden ausgeführt; scheitert einer, endet der Lauf mindestens
   mit `warnings`.

- **Mit Bedingung:** `post_success` läuft nach `success` und `warnings`, `post_error` nach
  `failed`, `aborted` und `not_started`. Beide laufen vor `post`, das oft aushängt.
- **Ausführung:** `/bin/sh -c`, eigene Sitzung ohne Terminal, Eingabe leer, Verzeichnis `/` (damit
  das Ziel nicht belegt ist). Prozesse im Hintergrund halten den Lauf nicht auf.
- **Angaben:** `{date}` wird durch `JJJJ-MM-TT_hhmmss` ersetzt. Alles andere steht in Variablen,
  nicht im Befehl, damit Pfade nicht als Shell-Code gelten: `ARTSYNC_JOB`, `ARTSYNC_JOB_FILE`,
  `ARTSYNC_SOURCE`, `ARTSYNC_TARGET`, `ARTSYNC_HOOK`, bei `post` auch `ARTSYNC_STATUS` (Status des
  Laufs oder `not_started`).
- **Zeitlimit und Abbruch:** `hooks.timeout_s` je Befehl (Standard 3600). Danach oder bei Strg+C
  bekommen der Befehl und alles, was er gestartet hat, SIGTERM und nach 5 s SIGKILL.
- **Log:** Befehl, Dauer, Ergebnis und die letzten 64 KiB der Ausgabe. Startet der Lauf nach `pre`
  nicht, bleibt das Log mit dem Status `not_started` erhalten; in die Historie kommt er nicht.

## Mehrere Jobs

`run` nimmt Jobs und Gruppen und führt sie nacheinander aus.

- Jeder Job wird einzeln geplant und bestätigt, unmittelbar bevor er läuft.
- Scheitert einer oder startet nicht, laufen die übrigen trotzdem. Strg+C beendet den
  laufenden, danach startet keiner mehr.
- Deaktivierte Jobs werden übersprungen, nicht lesbare Job-Dateien gemeldet (Exit-Code 2).
- Am Ende steht eine Tabelle mit allen Ergebnissen; der Exit-Code ist der höchste.
- Optionen, die eine Sicherheitsregel für einen bestimmten Fall aufheben (`--allow-deletions`,
  `--delete-first`, `--create-target`, `--allow-changed-device`, `--allow-unmounted-source`),
  gelten nur für einen einzelnen Job.

## Fortschritt und Abbruch

- Events: `Started`, `ItemStarted`, `BytesCopied`, `ItemDone`, `ItemFailed`, `Finished`
- Raten (MB/s, Dateien/s) und Restzeit-Schätzung
- Abbruch: sauber nach der aktuellen Datei, oder sofort (Temp-Datei verwerfen)
- Pause/Fortsetzen: manuell durch den Benutzer und automatisch bei Platzmangel
- Events zusätzlich: `Paused { reason }`, `Resumed`

## Log

Entschieden in 08/19, angelehnt an SyncBack.

- **HTML-Log pro Lauf**, global abgelegt:
  `~/.local/share/artsync/logs/<JJJJ-MM-TT_hhmmss>_<Gruppe>_<Job>.html`
  - Kopf: Job, Quelle → Ziel, Start/Ende, Dauer, Status, Summen je Aktion, Bytes, Rate
  - Abschnitte: Fehler (zuerst), Warnungen, ausgeführte Aktionen (einklappbar, `<details>`)
  - eigenständige Datei (CSS inline), im Browser lesbar, auch ohne artsync
  - bei sehr vielen Aktionen: nur Fehler/Warnungen vollständig, Aktionen begrenzt
    (z. B. erste 10 000) mit Hinweis auf die vollständige JSONL-Datei
- **Aufbewahrung:**
  - `logs.keep_successful = false` (Standard): Logs von Läufen mit Status `success` werden
    nach dem Lauf gelöscht; `warnings`, `failed`, `aborted` bleiben
  - `logs.keep_days` (Standard 90): ältere Logs werden aufgeräumt
- **Historie:** kleine Zusammenfassung pro Lauf (Datum, Dauer, Bytes, Anzahl, Status) in
  `~/.local/state/artsync/history.jsonl`. Sie bleibt immer erhalten, auch wenn das HTML-Log
  gelöscht wurde, und speist „Last run“/„Result“ in der Jobliste.
- **Intern** schreibt der Executor Ereignisse als JSON Lines. Daraus wird am Ende das HTML
  erzeugt. Die JSONL-Datei wird mit dem HTML zusammen behalten oder gelöscht.
- Jeder übersprungene Eintrag mit Pfad, geplanter Aktion, errno und Klartext;
  in der GUI filterbar („nur Fehler“)

Festlegungen bei der Umsetzung:

- **JSONL** hat denselben Namen wie das HTML und wird während des Laufs ungepuffert geschrieben
  (alle 10 s zusätzlich auf die Platte). Nach einem Absturz ist sie bis zur letzten fertigen
  Aktion vollständig; der nächste Lauf des Jobs erzeugt daraus das HTML (Status `interrupted`).
- **Begrenzung im HTML:** 10 000 Zeilen je Art von Aktion; Fehler, Konflikte und Warnungen immer
  vollständig.
- **Log nicht schreibbar:** Lässt es sich nicht anlegen, startet der Lauf nicht. Fällt es
  während des Laufs aus, läuft er weiter, meldet es sofort und endet mindestens mit `warnings`.
- **Dateinamen:** Zeilenumbrüche, unsichtbare Zeichen und ungültiges UTF-8 erscheinen maskiert in
  Anführungszeichen (`"a\nb"`, `"caf\xe9"`). In der JSONL stehen bei ungültigem UTF-8 zusätzlich
  die genauen Bytes (`path_hex`).
- **Aufräumen:** nur Logs desselben Jobs, erkannt an der Job-Datei in der ersten Zeile der JSONL,
  nicht am Dateinamen. `keep_days = 0` hebt alles auf.
- **Rechte:** nur für den Benutzer lesbar (0600).
- **Ort:** `$XDG_DATA_HOME/artsync/logs`. Direkt im Home-Verzeichnis legt artsync nie etwas an
  (08/19). Logs älterer Versionen unter `~/.local/state/artsync/logs` bleiben dort, erscheinen in
  der Historie und werden mit aufgeräumt. `~` am Anfang von `logs.dir` wird aufgelöst.

## Langsame Ziele (SMR-Platten, USB)

Hintergrund: Bei Backups auf USB-HDDs ist das **Schreiben** der Engpass, nicht der Scan.
Besonders SMR-Platten (z. B. WD50NDZW) schreiben zuerst in einen kleinen CMR-Puffer und
sortieren später in die überlappenden SMR-Spuren um. Ist der Puffer voll, bricht der
Durchsatz auf wenige MB/s ein. Der Page-Cache verschleiert das: Das Programm schreibt mit
RAM-Geschwindigkeit, danach staut sich ein großer Berg ungeschriebener Daten, und das
ganze System hängt beim Writeback. Drosseln von außen (z. B. SIGSTOP/SIGCONT bei rsync)
hilft deshalb nicht.

Maßnahmen im Executor:

1. **Dirty-Daten begrenzen:** nach jedem Block (Standard 16 MiB, einstellbar)
   `sync_file_range(SYNC_FILE_RANGE_WRITE | SYNC_FILE_RANGE_WAIT_AFTER)`. Es liegt nie mehr
   als ein kleiner Rest im RAM; die gemessene Rate ist die echte Plattenrate.
   Ersetzt bei diesem Modus das `fsync` pro Datei.
2. **Einbruch erkennen, in Schüben schreiben:** Schreiblatenz pro Block messen (gleitender
   Mittelwert). Steigt sie deutlich über den Ausgangswert, ist der Puffer voll: Pause
   (Standard 30 s, einstellbar), dann mit voller Rate weiter. Pausen und Rate werden geloggt.
3. **Sequenziell schreiben:** `parallel_copies = 1` für solche Ziele.
4. **Reihenfolge:** neue Dateien vor überschriebenen (Überschreiben ist für SMR am teuersten);
   innerhalb dessen in Plan-Reihenfolge, damit Verzeichnisse zusammenhängend geschrieben werden.
5. **Ziel nicht unnötig lesen:** Mit Fast Mode entfällt der Ziel-Scan, während die Platte
   noch umsortiert (zweiter Grund für 08, Frage 20).
6. **Ehrliche Anzeige:** echte Plattenrate statt RAM-Rate; Pausen als *Target busy, waiting*
   in der GUI und im Log.

Konfiguration (Job, `behaviour.slow_target`):

| Wert | Verhalten |
|---|---|
| `off` | normales Schreiben (Page-Cache, `fsync` gemäß `behaviour.fsync`); nach je 256 MiB ein `syncfs`, damit am Ende nicht minutenlang geschrieben wird (nicht bei `fsync = off`) |
| `bounded` | Dirty-Daten begrenzen (1), sequenziell (3) |
| `smr` | wie `bounded`, zusätzlich Einbruch-Erkennung mit Pausen (2) und Reihenfolge (4) |
| `auto` | Erkennung aus Gerät und Verhalten (siehe unten) |

Erkennung für `auto` (Entscheidung 08/21):
- **Gerät:** Über `/sys/dev/block/<maj:min>` bzw. udev (`ID_BUS=usb`, `ID_MODEL`) feststellen,
  ob das Ziel auf einer USB-Platte liegt und welches Modell es ist. Rotierend erkennt man an
  `queue/rotational = 1`.
- **Bekannte SMR-Modelle:** mitgelieferte Liste (Datei, erweiterbar), z. B.
  `WDC WD50NDZW-11BCSS1`. Treffer → `smr`, mit Hinweis in der GUI.
- **USB, rotierend, nicht in der Liste** → `bounded`.
- **Verhalten:** Erkennt der Executor bei `bounded` einen typischen SMR-Einbruch
  (Latenz steigt nach einigen GiB stark und bleibt hoch), schaltet er für den Rest des
  Laufs auf `smr` und schlägt vor, den Job dauerhaft auf `smr` zu stellen.
- Ergebnis der Erkennung steht im Log, damit nachvollziehbar ist, warum ein Lauf gedrosselt war.

Festlegungen bei der Umsetzung:

- **`fdatasync` statt `sync_file_range`:** Letzteres ist ohne `unsafe` nicht verfügbar. `fdatasync`
  leert zusätzlich den Cache der Platte und kostet etwas mehr. `fsync = per_file` gilt weiterhin.
- **Kleine Dateien** (und Reste) werden gesammelt und je Blockgröße mit einem `syncfs`
  geschrieben. Ihre Rate wird nicht gemessen, ein Einbruch fällt also nur bei großen Dateien auf.
- **Einbruch:** Der Mittelwert der letzten 8 Blöcke liegt unter einem Viertel der besten Rate und
  unter 30 MiB/s, und mindestens zwei Blöcke waren so langsam. Nach 5 erfolglosen Pausen in Folge
  läuft es ohne weiter, bis die Rate sich erholt.
- **`auto`** wechselt von `bounded` zu `smr` nach mindestens 2 GiB und zwei Einbrüchen in Folge.
- **Diese Werte sind nicht gemessen**, sondern vorsichtig gewählt; die Messung steht in 07 aus.
- Die Modelle stehen in `crates/artsync-core/src/smr-models.txt` (Anfang von `ID_MODEL`).

Systemseitig (ohne artsync, ab Kernel 6.2) lässt sich der Dirty-Speicher pro Gerät begrenzen:
`/sys/class/bdi/<maj:min>/strict_limit = 1` und `max_bytes` (z. B. 256 MiB), dauerhaft per
udev-Regel. Ein Hinweis darauf gehört in die Doku.

## Fast Mode (Phase 3b, direkt nach der Ausführung)

Wie „Fast Backup“ bei SyncBack: Zustand des Ziels nach jedem Lauf in einer DB speichern.
Beim nächsten Lauf wird nur die Quelle gescannt und gegen die DB verglichen. Das ist
deutlich schneller bei langsamen Zielen (USB-HDD, SMR-Platten, NAS). Regelmäßig (z. B. jeder
n-te Lauf) trotzdem einen vollständigen Ziel-Scan machen.

Festlegungen bei der Umsetzung (`artsync-core`: `saved`):

- **Einschalten:** pro Job mit `behaviour.fast_mode`, Standard aus. Kontrollscan bei jedem
  `full_scan_every`-ten Lauf (Standard 10) und mit `--full-scan`.
- **Speicherort:** `~/.local/state/artsync/state/<Job>_<Hash der Job-Datei>.state`, mit Prüfsumme,
  atomar geschrieben. Keine DB, weil immer der ganze Zustand gebraucht wird.
- **Wann gespeichert wird:** nach dem Lauf und vor den `post`-Hooks, bei `success` und `warnings`.
  Alles, was der Lauf angefasst hat, wird dafür aus dem Ziel neu gelesen.
- **Wann gelöscht wird:** vor jeder Ausführung, für alle Jobs, deren Ziel gleich ist, darin liegt
  oder es enthält. Ein Absturz hinterlässt also nie einen veralteten Zustand. Lässt er sich nicht
  löschen, startet der Lauf nicht.
- **Wann er nicht gilt:** anderer Datenträger, geänderter Job (Pfade, Vergleich, Filter, Löschen,
  Metadaten, Verhalten), beschädigte Datei.
- **Prüfung vor der Verwendung:** Inhalt des Wurzelverzeichnisses und 100 verteilte Einträge.
  Danach jeder Eintrag, den der Plan ändert, anlegt oder löscht. Weicht etwas ab, wird das Ziel
  gescannt und neu geplant. Gelöscht oder überschrieben wird so nur, was wirklich wie gespeichert ist.
- **Grenze:** Fremde Änderungen an Einträgen, die der Plan nicht betrifft, fallen erst beim
  Kontrollscan auf. Er nennt sie, der Lauf stellt sie richtig und endet mit `warnings`.
- **Immer mit Scan:** `xattr`/`acl` (nur im Ziel lesbar), `fsync = off`, weitere eingehängte
  Dateisysteme im Ziel, sowie der Lauf nach einer Änderung der Groß-/Kleinschreibung von Namen.

## Dienst, Queue und Zeitpläne

Entscheidungen des Benutzers (2026-12-22): Läuft der Dienst, führt er alles aus, sonst arbeitet die
GUI allein. Verpasste Läufe werden nachgeholt, je Zeitplan abschaltbar. Beim Einstecken wird je Job
gefragt oder gestartet. Befehle laufen ohne Aufsicht nur mit Freigabe je Job.

- **Ohne Aufsicht** heißt: Regeln wie bei `--yes`. Was eine Sicherheitsregel verletzt, wird nicht
  ausgeführt, sondern gemeldet.
- **Queue** (`queue`): höchstens `max_parallel` Läufe, je physischem Ziel-Datenträger bzw. Server
  höchstens `per_device`. Reihenfolge wie gestartet; auf demselben Datenträger überholt niemand.
  Während eine Frage offen ist, gibt der Lauf seinen Platz ab. Vergleiche warten nicht. Die Queue gilt
  je Prozess; `artsync run` kennt sie nicht. Zwei Läufe ins selbe Ziel verhindert wie bisher die Sperre.
- **Zeitpläne** (`schedule`): Ein neuer oder geänderter Zeitplan zählt ab jetzt, ein erneut
  aktivierter Job auch. Was erledigt ist, steht in `~/.local/state/artsync/schedule.json` und wird
  *vor* dem Start gespeichert. Bei der Zeitumstellung läuft eine übersprungene Uhrzeit danach, eine
  doppelte einmal.
- **Verpasst** ist ein Termin, der mehr als 2 Minuten vor Start des Dienstes bzw. Ende des Standby lag.
  Er wird einmal nachgeholt, frühestens 3 Minuten danach, egal wie viele Termine es waren.
- **Einstecken:** Der Dienst liest alle 2 s die Mount-Tabelle. Ist der Datenträger aus
  `target_device` zweimal hintereinander am Zielpfad, gilt er als neu verbunden. Beim Start des
  Dienstes schon verbundene zählen nicht. udev/UDisks2 ist dafür nicht nötig; Laufwerke, die nicht
  automatisch eingehängt werden, werden nicht bemerkt. Mehrere Jobs desselben Datenträgers ergeben
  eine Frage.
- **Fragen ohne Fenster:** Wird die GUI geschlossen, während ein Lauf auf eine Antwort wartet, wird er
  nach einer Minute aufgegeben. Laufende Jobs gehen weiter.
- **Ende des Dienstes** (SIGTERM, Abmelden): Läufe werden sauber beendet wie mit Strg+C, dafür
  hat er in der systemd-Unit 5 Minuten. Der nächste Lauf erledigt den Rest.
- **Benachrichtigungen:** Läufe ohne Aufsicht immer, andere nur ohne offenes Fenster. Standard: nur
  was nicht `success` war.

## Ergänzungen

<!-- Platz für eigene Punkte -->
