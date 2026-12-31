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

## Layout

Übernommen von artQSurround und artRecord, damit die Programme zusammengehören. Alle Seiten
benutzen dieselben Bausteine aus `layout.rs`; Farben und Schriften stehen in `appearance.rs`.

- **Kopf:** Logo, Name in Serifenschrift, Version und eine Zeile Beschreibung; rechts die Navigation
  **Jobs**, **History**, **Import**, **Settings** (Symbol über dem Text, die aktive Seite ist
  unterstrichen). Diese Seiten sind fest und haben kein ×.
- **Job-Tabs:** Jeder verglichene, laufende oder bearbeitete Job hat einen schließbaren Tab in einer
  zweiten Zeile. Ohne solche Tabs fehlt die Zeile.
- **Karten:** Inhalte stehen in Karten mit doppeltem Rahmen und kleiner Überschrift in Großbuchstaben.
  Die wichtigste Aktion einer Seite oder eines Dialogs hat die Akzentfarbe.
- **Formulare** (Settings, Editor, Import, Dialoge): Bezeichnung links, wo nötig mit einer Erklärung
  darunter, Eingabe rechts. Settings und Editor haben ab 1000 Punkten Breite zwei Spalten, sonst eine.
- **Editor:** Alle Abschnitte sind immer offen; Speichern, Schließen und die Fehler stehen unten in
  einer eigenen Karte und bleiben beim Scrollen sichtbar.
- **Job-Kasten** in Vergleich und Lauf: Name, Pfade und Aktionen; mit Rahmen in der Akzentfarbe,
  solange der Job läuft oder auf eine Antwort wartet.
- **Statusleiste** unten auf allen Seiten.
- **Farben:** *Standard* sind die warmen Farben der anderen Programme mit Bernstein als Akzent. Ein
  Test prüft in allen Themen, hell und dunkel, den Kontrast der Texte.
- **Schriften:** Noto Sans und Noto Serif, mitgeliefert (SIL Open Font License).
- **Kleine Fenster:** Unter 520 Punkten Höhe (auch durch Zoom) wird der Kopf einzeilig, Job-Tabs und
  Statusleiste scrollen seitlich statt umzubrechen. Passt eine Seite nicht, scrollt sie.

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
| Next run | nächster Termin des Jobs oder seiner Gruppe, oder „when connected“ |
| Status | idle · scanning · running (Fortschrittsbalken) · paused · error |

- Werkzeugleiste (farbiges Symbol neben dem Text): **Run** / **Run selected (n)**, **Compare**, **Stop**,
  **Edit**, **Delete**, **New job**, **New group**. *Run all* gibt es nicht, dafür Strg+A. History, Import
  und Settings stehen in der Navigation, die Historie eines Jobs in seinem Kontextmenü
- Doppelklick: Compare (Vorschau), nicht direkt Run
- Kontextmenü: Run, Compare, Edit, Duplicate, Delete, Move to group, Open source/target
- Mehrfachauswahl: mehrere Jobs gleichzeitig starten
- Gruppen: *New group* (auch innerhalb einer Gruppe) legt den Ordner an, auf Wunsch gleich mit dem
  ersten Job. Gruppen ohne Jobs sind sichtbar; nur solche lassen sich löschen
- Gruppe ausführen: Jobs der Gruppe nacheinander (oder parallel, falls in `group.json` erlaubt)
- Statusleiste: Anzahl laufender Jobs, Gesamtrate, wartende Rückfragen, Zustand des Dienstes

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

## Stand der Umsetzung

- Der Ablauf eines Laufs (Hooks, Scan, Rückfragen, Ausführung, Historie) liegt in
  `artsync_core::session`; CLI und GUI beantworten nur die Rückfragen.
- **Overrides:** Einträge können für diesen Lauf ausgenommen werden (*Leave out of this run*),
  mit allem, was davon abhängt: z. B. bleibt ein Ordner stehen, wenn etwas darin nicht
  gelöscht wird. „Trotzdem kopieren“ bei Konflikten gibt es bewusst nicht.
- **Vergleich und Lauf:** Ein gezeigter Plan wird nur ausgeführt, wenn er höchstens
  10 Minuten alt ist, der Job unverändert ist, keine Pre-Befehle liefen und kein anderer Lauf
  das Ziel benutzt hat. Sonst wird neu verglichen und neu gefragt.
- **Run startet sofort** (Kontextmenü, Werkzeugleiste, auch nach einem Vergleich). Gefragt wird nur,
  wenn eine Sicherheitsregel verletzt ist, der Job nicht freigegebene Befehle hat oder zuerst gelöscht
  werden soll. Wer jeden Plan vorher sehen will, schaltet das in *Settings* ein (`confirm_run`).
  Mehrere markierte Jobs laufen nacheinander; wer eine Regel verletzt, startet nicht, hält die anderen
  nicht auf und kann danach aus seinem Plan heraus gestartet werden.
- **Bestätigung** (falls gefragt wird): Zu viele Löschungen: Anzahl eintippen; andere Regeln
  (anderer Datenträger, fehlendes Zielverzeichnis, …): Häkchen je Regel.
- **Mehrere Jobs / Gruppen** laufen nacheinander, entweder mit Rückfrage je Plan oder ohne
  (*Run without asking*, entspricht `--yes`: verletzte Sicherheitsregeln verhindern den Job,
  Hooks nur mit eigenem Häkchen).
- **Editor:** Wurde die Datei inzwischen von außen geändert, wird gefragt. Die Filter-Vorschau
  läuft auf Knopfdruck, weil sie die Quelle scannt.
- **Duplicate** legt die Kopie deaktiviert an.
- **Beenden:** Laufende Jobs werden nach Rückfrage sauber gestoppt; auch bei Abmeldung. Wartet ein
  Lauf nur noch darauf, dass das Gerät alles geschrieben hat, schließt das Fenster sofort; der
  Prozess endet erst danach und trägt das Ergebnis in die Historie ein.
- **Exclude permanently…** (Kontextmenü, auch Mehrfachauswahl): legt Ausschlussregeln in der
  Syntax des Jobs an, für genau den Eintrag, den Namen, die Endung oder einen ganzen Ordner
  darüber; der Text ist vor dem
  Speichern änderbar, die Zahl der Treffer im Plan wird gezeigt. Mit
  `delete_excluded_in_target` warnt der Dialog, dass der nächste Lauf die Kopien löscht. Wartet
  ein Lauf auf die Bestätigung, werden die Treffer aus ihm ausgenommen. In FFS-Syntax werden
  Sonderzeichen in Namen zu `?`, weil es dort keine Maskierung gibt.
- **Ganze Ordner auslassen:** Kontextmenü *Leave out folder* / *Include folder again* mit allen
  Ordnern über dem Eintrag, auch in der Liste.
- **Platzbedarf:** eigene Zeile mit Bedarf, verfügbarem Platz und was fehlt. Zahlen und Warnungen
  gelten immer für den Plan ohne das Ausgelassene, auch nach *Exclude permanently…*.
  Der verfügbare Platz wird alle 2 s neu gelesen, solange ein Plan offen ist, und noch einmal beim Start.
- **Zu wenig Platz:** *Delete surplus files first* löscht vor dem Kopieren, ohne neuen Vergleich;
  *Only delete* lässt alles andere aus. Beides nicht, wenn Löschungen zurückgestellt sind.
- **Tab schließen:** Ein Vergleich oder ein Lauf, der auf eine Antwort wartet, endet sofort, der Plan
  wird freigegeben (auch im Dienst). Werden schon Dateien kopiert, läuft der Job in der Jobliste weiter.
- **Fortschritt:** Ein laufender Job zeigt höchstens 99 %. Sind alle Einträge fertig, steht dort, dass
  noch auf das Gerät gewartet wird. Jeder Job hat in der Spalte *Status* einen eigenen Balken, die
  Gruppe den Mittelwert ihrer laufenden Jobs, auch zugeklappt.
- **Spaltenbreiten:** Tabellen sind immer so breit wie das Fenster; gespeichert werden die Verhältnisse.
  Beim Ziehen machen die Spalten rechts davon Platz.
- **Gruppen** (Kontextmenü): alle Jobs ein- oder ausschalten, alle Gruppen auf- oder zuklappen, *Colors…*,
  *Rename…*. Umbenennen nimmt Historie, Reihenfolge und Zeitplan mit und geht nicht, solange ein Job
  der Gruppe läuft.
- **Veraltete Sicherungen:** Liegt der letzte erfolgreiche Lauf (auch mit Warnungen) länger als n Tage
  zurück, zeigt *Last run* sein Alter in der Warnfarbe („⚠ 9 days ago“), ab der doppelten Zeit in Rot;
  Zeitpunkt und Dauer des letzten Laufs stehen im Tooltip. Schlägt ein Job seitdem fehl, steht dort
  „⚠ success 11 days ago“. Die Gruppe zeigt die Anzahl („⚠ 3 outdated“), auch zugeklappt. Deaktivierte
  Jobs zählen nicht. n steht in den Settings (Standard 7, 0 = nie) und kann je Gruppe anders sein
  (*Outdated backups…*); Untergruppen erben es.
- **Symbol** je Job (Kontextmenü, auch Mehrfachauswahl, und Editor): Auswahl aus den Zeichen der
  mitgelieferten Schriften, keine Bilddateien.
- **Settings:** Farbthema (Standard, Slate, Nord, Solarized, Forest, je hell und dunkel), Schriftgröße und Zeilenhöhe der Tabellen, Rahmen um die Zeilen, Größe von allem
  (`look` in `ui-state.json`); parallele Jobs, Benachrichtigungen, Logs (`settings.json`). Änderungen
  gelten sofort; gespeichert wird auch beim Wechsel auf eine andere Seite und beim Beenden.
- **Grafik:** fest OpenGL (`glow`), rund 10 MB Grafikspeicher. Mit `wgpu` wären es über 200 MB. Meldungen
  eines Laufs lösen höchstens alle 50 ms ein neues Bild aus.
- **Grafiktreiber ausgefallen** (NVIDIA-Update ohne Neustart): Der OpenGL-Kontext lässt sich nicht
  anlegen. Das Programm startet sich dann einmal selbst neu und zeichnet mit Mesa auf der CPU
  (`gpu_fallback.rs`); eine schließbare Zeile oben bittet auf Deutsch um den Neustart des Rechners. Geht auch
  das nicht, erscheint eine Meldung.
- **Dienst:** Die Statusleiste zeigt, ob er läuft, und warnt, wenn Jobs von selbst starten sollen und
  er fehlt. Läuft er, bleiben seine Läufe beim Schließen des Fensters bestehen.
- **Automatic start** (Editor): Zeitplan, Verhalten beim Einstecken, Freigabe der Befehle. Die
  Freigabe verschwindet, sobald ein Befehl geändert wird. Kontextmenü einer Gruppe: *Schedule…*.
- **Mehrere Jobs:** wahlweise gleichzeitig, wenn die Ziel-Datenträger verschieden sind
  (Vorgabe aus `run_sequential` der Gruppe).
- **Tray** (vom Dienst): öffnen, laufende Jobs mit Stopp, *Run now* für aktivierte Jobs. *Run now*
  läuft ohne Rückfragen mit den Regeln von `--yes`.
- Noch offen: zentrale Strings.

## Ergänzungen

<!-- Platz für eigene Punkte -->
