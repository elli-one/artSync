# 08 – Entscheidungen und offene Fragen

Format: Frage · Optionen · **Entscheidung** · Umsetzung

## Technik

1. **Async (tokio) oder reine Threads?**
   **Entscheidung:** Core mit Threads + rayon + Channels.
   Umsetzung: 02. tokio höchstens im Daemon für IPC.

2. **io_uring verwenden?**
   **Entscheidung:** ja, testen.
   Umsetzung: hinter einer Abstraktion, Messung in Phase 7 (07). Standardpfad bleibt
   `copy_file_range`. Kommt io_uring bei vielen kleinen Dateien deutlich vorn raus, wird es
   vorgezogen.
   **Ergebnis (2026-12-22):** nicht schneller, wird nicht übernommen (07, Phase 7).

3. **Walker: `jwalk` oder eigener?**
   **Entscheidung:** eigener Walker, walkrs als Vorlage (Bewertung in 02).
   walkrs ist in Rust geschrieben, wird aber als Node.js-Paket ausgeliefert (API über napi,
   nicht auf crates.io) und liefert keine vollständigen stat-Daten. Sein sortierter Parallel-Walker (`walk_ordered.rs`) ist aber genau der
   richtige Ansatz.
   Lizenz: MIT (`LICENSE`), Übernahme von Code mit Copyright-Hinweis möglich.

4. **GUI-Toolkit**
   **Entscheidung:** egui.

5. **Konfigurationsformat**
   **Entscheidung:** JSON, eine Datei pro Job, Ordner = Gruppe (wie die heutige
   FreeFileSync-Struktur). Umsetzung: 03, Import: 09.

6. **IPC GUI ↔ Daemon**
   **Entscheidung:** kein D-Bus. Unix-Socket mit JSON.
   Umgesetzt als JSON-Zeilen statt REST (Begründung in 02).

## Verhalten

7. **Ziel neuer als Quelle**
   **Entscheidung:** immer überschreiben.

8. **Ausgeschlossene Dateien im Ziel**
   **Entscheidung:** liegen lassen, per Config umschaltbar (`filter.delete_excluded_in_target`).

9. **Owner/Gruppe**
   **Entscheidung:** wenn möglich kopieren, per Config (`metadata.owner = never | if_possible | always`).
   `if_possible` = versuchen, ohne Berechtigung still überspringen (05).

10. **Lesefehler in der Quelle**
    **Entscheidung:** Eintrag überspringen, Lauf als `failed` markieren, im Log anzeigen.
    Umsetzung: 05, „Fehlerbehandlung“.

11. **fsync**
    Erklärung jetzt in 05, Abschnitt „fsync“. Kurz: Ohne fsync liegen frisch kopierte
    Daten noch einige Sekunden nur im RAM-Cache; bei Stromausfall oder Abziehen der Platte
    können sie fehlen.
    Vorschlag: Standard `end_of_run` (einmal `syncfs` am Ende, schnell und sicher genug),
    `per_file` und `off` als Option.
    **Entscheidung:** wie Vorschlag, Standard `end_of_run`. Umsetzung: 05.

12. **Versionierung: Ordner im Ziel oder separater Pfad?**
    Erklärung jetzt in 05, Abschnitt „Löschen und Versionierung“. Kurz: Beim Spiegeln
    gelöschte oder überschriebene Dateien werden nicht sofort entfernt, sondern eine Zeit
    lang aufgehoben (wie SafeDelete bei SyncBack). Frage ist, wo.
    Vorschlag: im Ziel (`.artsync-versions/`), weil Verschieben dort ein `rename` ist
    (sofort, ohne Kopie). Separater Pfad als Option.
    **Entscheidung:** Standard ist **nicht aufheben** (`delete.mode = "delete"`), wegen
    Platzproblemen. Versionierung als Option, vorbereitet wie vorgeschlagen (Ordner im Ziel,
    separater Pfad optional). Umsetzung: 03, 05; Folge für den Import: 09.

## Sonstiges

13. **Lizenz**
    **Entscheidung:** MIT.

14. **Paketierung**
    **Entscheidung:** alles (cargo install, .deb, Flatpak), Phase 8 (07).

## Neu aus Runde 1

15. **FFS-Jobs mit mehreren Ordnerpaaren:** ein artsync-Job pro Paar oder ein Job mit
    mehreren Paaren? Vorschlag: ein Job pro Paar, zusammengefasst in einer Gruppe mit dem
    Namen der FFS-Datei (09).
    **Entscheidung:** wie Vorschlag.

16. **FFS-Jobs, die kein Spiegel sind** (TwoWay, Update, Custom): importieren als
    deaktivierter Mirror-Job mit Warnung, oder gar nicht importieren?
    Vorschlag: als deaktivierter Job mit deutlichem Hinweis (09).
    **Entscheidung:** wie Vorschlag.

17. **FFS-Import einmalig oder wiederholbar?** Wiederholter Import würde geänderte FFS-Dateien
    erneut übernehmen (Abgleich über `imported_from`). Vorschlag: einmalig mit Überschreib-Abfrage.
    **Entscheidung:** wie Vorschlag.

18. **Filter importierter Jobs:** FFS-Syntax nativ behalten (`filter.syntax = "ffs"`) oder
    in Globs umwandeln? Vorschlag: nativ behalten, weil eine Umwandlung in Randfällen anders
    matcht (09).
    **Entscheidung:** wie Vorschlag.

## Neu aus Runde 3

19. **Logs** (Ergänzung aus dem Review)
    **Entscheidung:** Log pro Lauf als **HTML**, global abgelegt, Dateiname nach Datum
    (wie bei SyncBack). Logs ohne Fehler dürfen verworfen werden.
    Umsetzung (05):
    - HTML unter `~/.local/state/artsync/logs/<JJJJ-MM-TT_hhmmss>_<Gruppe>_<Job>.html`
    - Option `logs.keep_successful` (global, pro Job überschreibbar), Standard `false`:
      HTML von Läufen mit Status `success` wird nach dem Lauf gelöscht. `warnings`,
      `failed` und `aborted` bleiben immer erhalten.
    - Die kurze Zusammenfassung (Datum, Dauer, Bytes, Status) bleibt immer in der Historie,
      sonst wären „Last run“ und „Result“ in der Jobliste leer.
    - Zusätzlich aufräumen: `logs.keep_days` (Standard 90).
    **Offen:** Ist `~/.local/state/artsync/logs/` (Linux-Standard für solche Daten) recht,
    oder sollen die Logs sichtbarer liegen, z. B. `~/artsync/logs/`?
    **Entscheidung:**
    `~/artsync/logs/` ist link nach ~/.local/state/artsync/logs/
    **Geändert (2026-12-22):** Logs unter `~/.local/share/artsync/logs/`, kein Link. artsync legt
    nie einen Ordner direkt unter `~` an.
    

## Neu aus den Messungen (07, Phase 1)

20. **Fast Mode vorziehen?** Auf dem NAS ist der Scan an der Grenze des Servers (so schnell
    wie `find`); ein Lauf mit NAS als Ziel kostet jedes Mal den vollen Ziel-Scan.
    Fast Mode: Zustand des Ziels nach jedem Lauf speichern, beim nächsten Lauf nur die
    Quelle scannen und gegen den gespeicherten Zustand vergleichen; regelmäßig ein voller
    Kontrollscan.
    Vorschlag: direkt nach Phase 3 (Ausführung) umsetzen, statt in Phase 7, weil die
    Zustandsdatei erst nach einem echten Lauf sinnvoll geschrieben werden kann.
    **Entscheidung:** wie Vorschlag. Umsetzung: neue Phase 3b in 07.
    lt Vorschlag

21. **Langsame Ziele: Standardwert für `behaviour.slow_target`?** Vorschlag: `off` für neue
    Jobs, bis `auto` zuverlässig ist; für Jobs auf die SMR-Platte von Hand `smr`.
    **Entscheidung:** wie Vorschlag (`off` als Standard, `smr` von Hand). Zusätzlich bei
    USB-Platten prüfen, ob sie ins Schema „langsames Ziel“ passen, z. B. anhand des Modells
    (bekanntes SMR-Modell: `WDC WD50NDZW-11BCSS1`). Umsetzung: 05, Modus `auto`.

## Neu aus Phase 2

22. **Reserve bei der Platzprüfung:** Wie viel Platz soll auf dem Ziel frei bleiben?
    **Entscheidung:** 1 % des Dateisystems, höchstens 1 GiB. Fester Wert, keine Job-Option.
    Umsetzung: 04.

23. **Rechte und Owner auf Zielen, die sie nicht speichern** (FAT, exFAT, normale SMB-Mounts):
    **Entscheidung:** nicht vergleichen, Hinweis im Plan; `owner = always` wird weiterhin
    verglichen. Umsetzung: 04.

24. **`RenameCase` auf Zielen, die Groß-/Kleinschreibung unterscheiden?**
    **Entscheidung:** ja, bei gleichem Typ und eindeutiger Zuordnung. Umsetzung: 04.

## Neu aus Phase 3

25. **Mehr Löschungen als `max_delete_percent`:**
    **Entscheidung:** extra bestätigen. Im Terminal die Zahl der Löschungen eintippen;
    `--yes` reicht nicht, zusätzlich ist `--allow-deletions <Zahl>` nötig. Umsetzung: 05.

26. **Löschen, wenn beim Kopieren Fehler auftraten?**
    **Entscheidung:** nein. Die Löschungen entfallen in diesem Lauf und werden beim nächsten
    fehlerfreien nachgeholt, weil die nicht kopierte Datei die verschobene Fassung einer zu
    löschenden sein kann. Das gilt auch bei Lesefehlern im Scan und bei Konflikten.
    Nachteil: Eine dauerhaft unlesbare Datei verhindert das Aufräumen.

27. **Platz reicht nur, wenn zuerst gelöscht wird:**
    **Entscheidung:** Der Lauf startet nicht; `--delete-first` löscht bewusst vor dem Kopieren.

28. **Wann läuft ein `pre`-Hook?**
    **Entscheidung:** vor dem Scan. Zwei Bestätigungen: zuerst die Befehle, dann der Plan.
    Umsetzung: 05, „Hooks“.

29. **Hooks bei `run --yes`?**
    **Entscheidung:** nur mit zusätzlichem `--allow-hooks`; sonst werden die Befehle gezeigt und
    nichts geändert.

30. **Wann läuft ein `post`-Hook?**
    **Entscheidung:** immer, auch nach Fehlern, nach Abbruch und wenn der Lauf nach dem
    `pre`-Hook nicht startet. Das Ergebnis steht in `ARTSYNC_STATUS`.

## Ergänzungen

<!-- Platz für eigene Fragen -->

