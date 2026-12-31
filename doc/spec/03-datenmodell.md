# 03 – Datenmodell

Erster Entwurf. Namen und Felder sind zur Diskussion.

## Dateisystem-Eintrag

```rust
pub struct Entry {
    pub rel_path: PathBuf,      // relativ zur Job-Wurzel
    pub kind: Kind,
    pub size: u64,
    pub mtime: Timestamp,       // Sekunden + Nanosekunden
    pub mode: u32,              // Rechte
    pub uid: u32,
    pub gid: u32,
    pub dev: u64,               // für Dateisystemgrenzen
    pub ino: u64,               // für Hardlink-Erkennung
    pub nlink: u64,
}

pub enum Kind {
    File,
    Dir,
    Symlink { target: PathBuf },
    Other,                      // FIFO, Socket, Gerätedatei → werden übersprungen
}
```

Scan-Ergebnis: `ScanResult { root, entries /* sortiert */, errors, excluded, other_fs, stats }`.
`excluded` (mit Grund) und `other_fs` (nicht betretene Mountpoints) braucht der Vergleich,
damit nichts gelöscht wird, was nur nicht untersucht wurde (siehe 04).

## Unterschied

```rust
pub enum DiffKind {
    OnlySource,                     // neu
    OnlyTarget,                     // im Ziel überzählig
    Differs(DiffReasons),           // beide vorhanden, Inhalt/Metadaten unterschiedlich
    TypeMismatch { src: Kind, dst: Kind },
    Equal,
}

bitflags! {
    pub struct DiffReasons: u16 {
        const SIZE  = 1 << 0;
        const MTIME = 1 << 1;
        const CONTENTS = 1 << 2;    // gleiche Größe, anderer Inhalt (`compare.method = "hash"`)
        const MODE  = 1 << 3;
        const OWNER = 1 << 4;
        const XATTR = 1 << 5;
        const LINK_TARGET = 1 << 6;
        const NAME_CASE = 1 << 7;   // nur Schreibweise des Namens
        const HARD_LINK = 1 << 8;
        const TIME = 1 << 9;        // Inhalt verglichen und gleich, nur die Zeit weicht ab
    }
}
```

## Aktion und Plan

```rust
pub enum Action {
    CreateDir,
    CopyNew,
    Overwrite,          // Inhalt neu kopieren
    UpdateMeta,         // nur Metadaten anpassen
    SetDirTimes,        // Verzeichnis-mtime setzen (weicht ab oder ändert sich durch den Lauf)
    RenameCase,         // nur Schreibweise anpassen (Quelle hat Vorrang), siehe 04
    DeleteFile,
    DeleteDir,
    Skip(SkipReason),   // mit Grund, z. B. Excluded, SourceUnreadable, NotEmpty
    Conflict(String),   // erfordert Entscheidung
}

pub struct PlanItem {
    pub rel_path: PathBuf,              // Pfad zum Zeitpunkt der Ausführung (nach den Umbenennungen)
    pub rename_from: Option<PathBuf>,   // nur bei RenameCase
    pub kind: Kind,
    pub diff: DiffKind,
    pub action: Action,                 // vom Planer berechnet
    pub user_override: Option<Action>,  // vom Benutzer gesetzt
    pub bytes: u64,
    pub frees: u64,                     // wird auf dem Ziel frei
}

pub struct Plan {
    pub job_id: String,
    pub job_name: String,
    pub source: PathBuf,
    pub target: PathBuf,
    pub delete_mode: DeleteMode,        // bei `versioned` heißt Löschen: verschieben
    pub items: Vec<PlanItem>,           // in Ausführungsreihenfolge
    pub summary: PlanSummary,           // Anzahl + Bytes je Aktion
    pub space: SpaceCheck,              // höchster Bedarf, Änderung, Reserve, verfügbar
    pub warnings: Vec<SafetyWarning>,
    pub errors: Vec<String>,            // Scan-Fehler beider Seiten
}
```

## Ablage der Jobs

**Entschieden:** eine JSON-Datei pro Job, Ordner = Gruppe (angelehnt an die Struktur,
in der die FreeFileSync-Jobs heute liegen, siehe 09).

```
~/.config/artsync/
├── settings.json                 # globale Einstellungen (u. a. Logs, siehe unten)
├── ui-state.json                 # Fenster, Spalten, Sortierung (siehe 06)
└── jobs/
    ├── Daily/                    # Gruppe „Daily“
    │   ├── home-usb.json
    │   └── projects-usb.json
    ├── NAS/                      # Gruppe „NAS“
    │   ├── photos-usb.json
    │   └── music-usb.json
    └── single-job.json           # Job ohne Gruppe
```

- Gruppenname = Ordnername, Jobname = `name` in der Datei (Dateiname ist nur der Schlüssel).
- Unterordner sind verschachtelte Gruppen (z. B. `NAS/Fotos/`).
- Die Reihenfolge in einer Gruppe steht optional in `jobs/<Gruppe>/group.json`
  (`order`: Jobs und Untergruppen; was fehlt, folgt alphabetisch, Jobs vor Untergruppen).
  Dazu `run_sequential` (Standard `true`; sonst laufen Jobs mit verschiedenen Ziel-Datenträgern
  gleichzeitig) und `schedule`, der Zeitplan für alle aktivierten Jobs der Gruppe samt
  Untergruppen. `background` und `text` färben die Jobs der Gruppe in der Jobliste (`red`, `orange`,
  `yellow`, `green`, `teal`, `blue`, `purple`, `pink`, `gray`); Untergruppen erben, was sie nicht setzen.
  `outdated_days` ersetzt für die Gruppe samt Untergruppen die globale Einstellung (`0` = nie).
- `icon` eines Jobs (optional): `{"symbol": "📷", "color": "blue"}`, steht in der Jobliste vor dem Namen.
- Hat ein Job dieselbe ID wie eine Gruppe, meint `Gruppe/` die Gruppe.
- Jede Job-Datei trägt `format_version`, damit spätere Formatänderungen migriert werden können.

### settings.json (Auszug)

```json
{
  "format_version": 1,
  "logs": {
    "dir": "~/.local/share/artsync/logs",
    "keep_successful": false,
    "keep_days": 90
  },
  "queue": { "max_parallel": 4, "per_device": 1 },
  "notifications": "problems",
  "outdated_days": 7
}
```

`notifications`: `never`, `problems` (Standard) oder `all`. `outdated_days`: nach so vielen Tagen ohne
erfolgreichen Lauf gilt ein Job als veraltet (`0` = nie); der Standardwert wird nicht geschrieben.

## Automatischer Start (`automation` im Job)

```json
"automation": {
  "schedule": {
    "when": { "every": "day", "at": ["02:30", "18:00"], "weekdays": ["mon", "fri"] },
    "catch_up": true
  },
  "on_connect": "ask",
  "approved_commands": "9f2c51d07be3a844"
}
```

- `when`: `day` (Uhrzeiten, optional Wochentage), `month` (`day`, `at`; in kürzeren Monaten der
  letzte Tag) oder `hours` (`hours`: Abstand zum letzten Mal). Ortszeit.
- `on_connect`: `nothing` (Standard), `ask`, `run`. Verlangt `target_device`.
- `approved_commands`: Prüfsumme der Befehle, die ohne Aufsicht ausgeführt werden dürfen. Passt sie
  nicht zu den Befehlen, startet der Job nicht von selbst.
- Der Abschnitt fehlt in der Datei, wenn nichts davon benutzt wird.

## Job (Konfiguration)

```json
{
  "format_version": 1,
  "name": "Home → USB-HDD",
  "source": "/home/user",
  "target": "/media/user/usb-backup/home",

  "target_device": { "fs_uuid": "1234-ABCD" },

  "compare": {
    "method": "size_mtime",
    "mtime_tolerance_ms": 2000,
    "ignore_time_shift_hours": [1]
  },

  "filter": {
    "syntax": "glob",
    "include": ["*"],
    "exclude": ["**/.cache/**", "**/node_modules/**", "**/target/**"],
    "case_sensitive": false,
    "delete_excluded_in_target": false
  },

  "delete": {
    "mode": "delete",
    "version_dir": ".artsync-versions",
    "version_overwritten": false,
    "keep_days": 30
  },

  "metadata": {
    "times": true,
    "mode": true,
    "owner": "if_possible",
    "xattr": false,
    "acl": false
  },

  "behaviour": {
    "symlinks": "copy_link",
    "one_filesystem": true,
    "hardlinks": false,
    "parallel_copies": 2,
    "fsync": "end_of_run",
    "on_target_full": "pause",
    "slow_target": "off",
    "slow_block_mib": 16,
    "slow_pause_s": 30,
    "fast_mode": false,
    "full_scan_every": 10
  },

  "safety": {
    "max_delete_percent": 20,
    "abort_if_source_empty": true
  },

  "hooks": {
    "pre": [],
    "post": ["btrfs subvolume snapshot -r /media/user/usb-backup /media/user/usb-backup/.snap/{date}"],
    "timeout_s": 3600
  },

  "logs": { "keep_successful": null },

  "enabled": true,
  "imported_from": null
}
```

### Feldbeschreibung (Auswahl)

| Feld | Werte | Bedeutung |
|---|---|---|
| `compare.method` | `size_mtime` · `hash` · `size_only` | Vergleichsmethode; `hash` = nach Inhalt (04) |
| `compare.ignore_time_shift_hours` | z. B. `[1]` | mtime-Versatz um genau ±n h ignorieren (Sommerzeit/FAT) |
| `filter.syntax` | `glob` · `ffs` | Mustersyntax; `ffs` für importierte Jobs (siehe 09) |
| `filter.delete_excluded_in_target` | `false` (Standard) | ausgeschlossene Dateien im Ziel liegen lassen |
| `delete.mode` | `delete` (Standard) · `versioned` · `never` | Umgang mit überzähligen Dateien im Ziel; `version_*` und `keep_days` gelten nur bei `versioned` |
| `logs.keep_successful` | `null` (global) · `true` · `false` | überschreibt die globale Einstellung für diesen Job (05) |
| `metadata.owner` | `never` · `if_possible` · `always` | `if_possible`: kopieren, wenn erlaubt (root oder `CAP_CHOWN`), sonst still überspringen; `always`: fehlender Owner gilt als Fehler |
| `behaviour.symlinks` | `copy_link` · `follow` · `skip` | Symlinks als Link kopieren, auflösen oder ignorieren |
| `behaviour.fsync` | `per_file` · `end_of_run` · `off` | siehe 05 |
| `behaviour.slow_target` | `off` · `bounded` · `smr` · `auto` | Schreibverhalten für langsame Ziele (SMR/USB), siehe 05 |
| `behaviour.slow_block_mib` · `slow_pause_s` | 1–1024, Standard 16 · Standard 30 | Blockgröße und Pause für langsame Ziele |
| `behaviour.verify` | `false` (Standard) · `true` | jede Kopie vom Gerät zurücklesen und mit der Quelle vergleichen (05) |
| `behaviour.fast_mode` | `false` (Standard) · `true` | Ziel nicht scannen, sondern gegen den gespeicherten Zustand vergleichen (05) |
| `behaviour.full_scan_every` | ab 1, Standard 10 | im Fast Mode bei jedem n-ten Lauf das Ziel trotzdem scannen |
| `behaviour.hardlinks` | `false` (Standard) · `true` | Hardlinks der Quelle im Ziel nachbilden (04, 05) |
| `hooks.pre` · `hooks.post` | Shell-Befehle | vor dem Scan bzw. am Ende, siehe 05 |
| `hooks.post_success` · `hooks.post_error` | Shell-Befehle | nur nach `success`/`warnings` bzw. nur nach allem anderen, jeweils vor `post` |
| `hooks.timeout_s` | Standard 3600, `0` = ohne Grenze | Zeitlimit je Befehl |
| `behaviour.on_target_full` | `pause` · `abort` | `pause` wartet nur im Terminal; mit `--yes` oder ohne Terminal wird abgebrochen (siehe 05) |
| `imported_from` | Pfad oder `null` | Quelle bei FFS-Import (siehe 09) |

Für den FFS-Import kommen noch hinzu (siehe 09): `filter.size_min`, `filter.size_max`,
`filter.time_span`, `behaviour.retry`, `behaviour.retry_delay_s`, `notes`.

Hinweis: JSON kennt keine Kommentare. Wer Job-Dateien von Hand pflegt, findet die
Erklärung der Felder hier bzw. später in einem JSON-Schema (`artsync schema`), das Editoren
wie VS Code zur Vervollständigung nutzen können.

## Ergänzungen

<!-- Platz für eigene Punkte -->
