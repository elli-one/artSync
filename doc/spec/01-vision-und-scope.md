# 01 – Vision und Scope

## Motivation

- **SyncBackSE (Windows):** gutes Profilkonzept, Versionierung (SafeDelete), Fast Backup,
  Gruppen, Zeitpläne. Unter Linux nicht verfügbar.
- **FreeFileSync (Linux):** funktioniert, aber
  - die Oberfläche ist unübersichtlich und verstellt sich ständig (Spalten, Layout),
  - es läuft immer nur ein Backup-Prozess zur selben Zeit.

artsync soll das Beste aus beiden verbinden: nativ unter Linux, schnell, mit klarer
Vorschau und mehreren Jobs.

## Ziele (Version 1)

1. **1:1-Spiegel** Quelle → Ziel (Einweg). Das Ziel entspricht danach exakt der Quelle
   (unter Berücksichtigung der Filter).
2. **Analyse vor Aktion:** Quelle und Ziel scannen, Unterschiede ermitteln, daraus einen
   Plan mit konkreten Aktionen erzeugen und anzeigen.
3. **Eingriff des Benutzers:** einzelne Aktionen im Plan überschreiben (z. B. „nicht löschen“).
4. **Sicher:** keine halb geschriebenen Dateien, kein versehentliches Leerräumen des Ziels,
   gelöschte und überschriebene Dateien werden optional versioniert.
5. **Mehrere Jobs:** beliebig viele Profile, mehrere können parallel laufen.
6. **Stabile Oberfläche:** Layout und Spalten bleiben, wie der Benutzer sie eingestellt hat.
7. **Bedienbar ohne GUI:** CLI für Skripte, Tests und Zeitpläne.

## Nicht-Ziele (Version 1)

- Bidirektionaler Sync / Zwei-Wege-Abgleich
- Deduplizierende oder inkrementelle Archiv-Backups (dafür gibt es restic/borg)
- Cloud-Ziele (S3, Google Drive …)
- Verschlüsselung und Kompression
- Windows/macOS-Unterstützung

## Typische Einsatzszenarien

- Home- oder Projektverzeichnisse auf eine externe USB-HDD spiegeln
- Datenbestände auf ein NAS spiegeln (über SMB/NFS-Mount)
- Spiegel auf btrfs-Ziel, dort anschließend Snapshot (über Hook)
- NAS-Verzeichnisse (als lokale Mounts) auf eine externe USB-HDD spiegeln
  (Quelle ist ein Netzwerk-Mount → Prüfung „Quelle gemountet und nicht leer“ ist hier besonders wichtig, siehe 05)

## Ergänzungen

<!-- Platz für eigene Punkte -->
