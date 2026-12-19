# 06 – GUI

## Prinzipien

- **Die Oberfläche ist englisch** (Beschriftungen, Meldungen, Log-Texte für den Benutzer).
  Die Spezifikation bleibt deutsch; Begriffe aus der UI stehen hier in Englisch,
  z. B. *Compare*, *Run*, *Paused (target full)*. Strings zentral halten, damit
  später ggf. Übersetzungen möglich sind.
- Die GUI enthält **keine** Sync-Logik, nur Darstellung und Bedienung der Core-API.
- **Layout bleibt stabil:** Fenstergröße, Splitter, Spaltenbreiten, Sortierung und Filter
  werden pro Ansicht (und pro Job) gespeichert und nie automatisch zurückgesetzt.
  Speicherort: `~/.config/artsync/ui-state.json`.
- Mehrere Jobs sind gleichzeitig sichtbar und können parallel laufen.
- Große Pläne (100k+ Einträge) müssen flüssig bleiben → virtualisierte Listen.

## Ansichten

### 1. Jobliste (Hauptfenster)

Angelehnt an das Hauptfenster von SyncBackSE: eine zentrale Profilliste, in der man
auf einen Blick sieht, was wann zuletzt gelaufen ist und ob es geklappt hat.

| Spalte (UI) | Inhalt |
|---|---|
| Name | Jobname; Gruppen als aufklappbare Knoten (Ordnerstruktur aus 03) |
| Source → Target | Pfade (gekürzt, voller Pfad als Tooltip) |
| Target | ✓ / ✗ (Datenträger erkannt) |
| Last run | Datum/Uhrzeit, Dauer |
| Result | success · warnings · failed · aborted (farbig) |
| Next run | geplanter nächster Lauf (sobald Zeitpläne existieren) |
| Status | idle · scanning · running (Fortschrittsbalken) · paused · error |

- Werkzeugleiste: **Compare**, **Run**, **Stop**, **Edit**, **Log**, **New**, **Import…**
- Doppelklick: Compare (Vorschau), nicht direkt Run
- Kontextmenü: Run, Compare, Edit, Duplicate, Delete, Move to group, Open source/target
- Mehrfachauswahl: mehrere Jobs gleichzeitig starten
- Gruppe ausführen: Jobs der Gruppe nacheinander (oder parallel, falls in `group.json` erlaubt)
- Statusleiste: Anzahl laufender Jobs, Gesamtrate

**Beim ersten Start** (keine Jobs vorhanden): Dialog *Import from FreeFileSync?* mit
Ordnerauswahl, danach Vorschau der erkannten Jobs (siehe 09). Der Import ist auch
jederzeit über *Import…* erreichbar.

### 2. Vergleichsansicht (pro Job, eigener Tab oder Fenster)

- Kopf: Zusammenfassung je Aktion (Anzahl, Bytes), Platzbedarf, Warnungen
- Filterleiste: Toggle-Buttons pro Aktionstyp (Neu · Überschreiben · Meta · Löschen ·
  Konflikt · Gleich), Textsuche
- Liste oder Baum umschaltbar:
  - Pfad, Aktion (Icon + Farbe), Grund (Größe/mtime/…), Größe Q/Z, mtime Q/Z
- Kontextmenü pro Eintrag (auch Mehrfachauswahl): Aktion überschreiben
  (überspringen, nicht löschen, trotzdem kopieren), im Dateimanager öffnen, Pfad kopieren
- Optional: „Diese Regel dauerhaft als Filter übernehmen“
- Button „Ausführen“ (mit Bestätigung, wenn Sicherheitswarnungen vorliegen)

### 3. Lauf / Fortschritt

- Gesamtfortschritt (Bytes, Dateien), Rate, Restzeit
- Aktuelle Datei(en)
- Fehlerliste live
- Abort / Pause / Resume
- Bei Platzmangel: Banner *Target full*, freier/benötigter Platz, Buttons **Continue** und **Abort** (siehe 05)

### 4. Job-Editor

- Formular für alle Job-Einstellungen
- Ziel-Datenträger per Auswahl aus angeschlossenen Laufwerken (UUID wird übernommen)
- Filter mit Live-Vorschau (welche Pfade werden ausgeschlossen)
- Die JSON-Datei bleibt die Quelle der Wahrheit (auch per Hand editierbar,
  Änderungen von außen werden erkannt und neu geladen)

### 5. Historie / Log

- Liste vergangener Läufe aus der Historie (bleibt auch ohne HTML-Log erhalten)
- **Open log**: öffnet das HTML-Log im Standardbrowser (`xdg-open`), sofern noch vorhanden
- Hinweis bei erfolgreichen Läufen: *Log discarded (no errors)*

## Toolkit-Wahl

| Toolkit | Pro | Contra |
|---|---|---|
| **egui / eframe** | sehr schnell produktiv, virtualisierte Tabellen (`egui_extras`), einfach | nicht nativer Look, Immediate Mode |
| **Slint** | deklarativ, sieht gut aus, performant | eigene DSL, Lizenzmodell beachten |
| **gtk4-rs / relm4** | am nativsten unter Cinnamon, Systemintegration | mehr Boilerplate, große Listen aufwendiger |
| **iced** | Elm-Architektur, reines Rust | API noch in Bewegung |

**Entschieden: egui / eframe.**

## Später

- Tray-Icon (laufende Jobs, Schnellstart)
- Desktop-Benachrichtigungen bei Ende/Fehler
- GUI als Client des Daemons (Jobs laufen weiter, wenn die GUI geschlossen wird)

## Ergänzungen

<!-- Platz für eigene Punkte -->
