//! Creates the HTML page of a run from its JSON log.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use jiff::{Timestamp, tz::TimeZone};
use serde_json::Value;

use crate::format::human_bytes;
use crate::log::shown_path;

/// Actions listed per section; the JSON log always contains all of them.
const MAX_ROWS: usize = 10_000;

const STYLE: &str = "\
body{font:15px/1.45 system-ui,sans-serif;max-width:75rem;margin:2rem auto;padding:0 1rem;\
color:#222;background:#fff}\
h1{font-size:1.4rem}table{border-collapse:collapse}\
th,td{text-align:left;vertical-align:top;padding:.15rem 1rem .15rem 0}th{font-weight:600}\
.n{text-align:right}.p{white-space:pre-wrap;overflow-wrap:anywhere;font-family:monospace}\
.dim{color:#666}summary{cursor:pointer;font-weight:600;margin-top:1rem}\
.status{padding:.1rem .6rem;border-radius:.3rem;color:#fff}\
.success{background:#287233}.warnings{background:#9a6200}\
.failed,.aborted,.interrupted,.not_started{background:#b3261e}\
@media(prefers-color-scheme:dark){body{color:#ddd;background:#1b1b1b}.dim{color:#999}}";

struct Section {
    title: &'static str,
    /// Expanded, and never shortened.
    important: bool,
    open: bool,
    count: u64,
    rows: Vec<String>,
}

const SECTIONS: [(&str, bool, bool); 16] = [
    ("Errors", true, true),
    ("Conflicts (not processed)", true, true),
    ("Warnings", true, true),
    ("Deleted", false, true),
    ("Overwritten", false, true),
    ("Not deleted because of errors", false, true),
    ("Copied", false, false),
    ("Renamed", false, false),
    ("Directories created", false, false),
    ("Metadata updated", false, false),
    ("Directory times set", false, false),
    ("Skipped", false, false),
    ("Cleaned up", false, false),
    ("Hard links created", false, false),
    ("Pauses and notes", false, true),
    ("Commands", true, true),
];

fn section_of(v: &Value) -> Option<usize> {
    Some(match (v["event"].as_str()?, v["action"].as_str()) {
        ("failed", _) => 0,
        ("conflict", _) => 1,
        ("warning", _) => 2,
        ("paused" | "resumed" | "note", _) => 14,
        ("hook", _) => 15,
        ("postponed", _) => 5,
        ("skipped", _) => 11,
        ("temp_removed" | "versions_expired", _) => 12,
        ("done", Some(action)) => match action {
            "delete_file" | "delete_dir" => 3,
            "overwrite" => 4,
            "copy_new" => 6,
            // Another name of the new contents.
            "hard_link"
                if v["reasons"]
                    .as_array()
                    .is_some_and(|r| r.iter().any(|r| r == "size" || r == "mtime")) =>
            {
                4
            }
            "hard_link" => 13,
            "rename_case" => 7,
            "create_dir" => 8,
            "update_meta" => 9,
            "set_dir_times" => 10,
            _ => return None,
        },
        _ => return None,
    })
}

/// Writes the page next to the log and returns its path.
pub(crate) fn render(jsonl: &Path) -> io::Result<PathBuf> {
    let mut sections = SECTIONS.map(|(title, important, open)| Section {
        title,
        important,
        open,
        count: 0,
        rows: Vec::new(),
    });
    let (mut start, mut end, mut versions) = (Value::Null, Value::Null, None);
    let mut last_time = None;
    let mut unreadable = 0u64;
    // By bytes: a torn line may end in the middle of a character.
    for line in BufReader::new(File::open(jsonl)?).split(b'\n') {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else {
            unreadable += 1;
            continue;
        };
        last_time = time(&v["time"]).or(last_time);
        match v["event"].as_str() {
            Some("start") => start = v,
            // Older logs have everything in the first line.
            Some("plan") => {
                if let (Some(s), Value::Object(p)) = (start.as_object_mut(), v) {
                    for (k, v) in p {
                        s.entry(k).or_insert(v);
                    }
                }
            }
            Some("end") => end = v,
            Some("versions_in") => versions = shown_path(&v, "path"),
            _ => {
                if let Some(i) = section_of(&v) {
                    let s = &mut sections[i];
                    s.count += 1;
                    if s.important || s.rows.len() < MAX_ROWS {
                        s.rows.push(row(&v));
                    }
                }
            }
        }
    }

    let html = jsonl.with_extension("html");
    let tmp = jsonl.with_extension("html.tmp");
    let write = || -> io::Result<()> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        let mut out = BufWriter::new(file);
        head(&mut out, &start, &end, versions.as_deref(), last_time)?;
        if unreadable > 0 {
            writeln!(
                out,
                "<p><b>{unreadable} lines of the log are incomplete.</b></p>"
            )?;
        }
        for s in sections.iter().filter(|s| s.count > 0) {
            section(&mut out, s, jsonl)?;
        }
        let name = jsonl.file_name().unwrap_or_default().to_string_lossy();
        writeln!(
            out,
            "<p class=dim>All entries with their times: {}</p>\n</body></html>",
            escape(&name)
        )?;
        out.into_inner()?.sync_data()?;
        fs::rename(&tmp, &html)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    Ok(html)
}

fn head(
    out: &mut impl Write,
    start: &Value,
    end: &Value,
    versions: Option<&str>,
    last_time: Option<Timestamp>,
) -> io::Result<()> {
    let text = |v: &Value| escape(v.as_str().unwrap_or_default());
    // Without an end, the process was killed or the system crashed.
    let status = end["status"].as_str().unwrap_or("interrupted");
    writeln!(
        out,
        "<!DOCTYPE html>\n<html lang=en><head><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width\">\
         <title>{name} – {status}</title><style>{STYLE}</style></head><body>\n\
         <h1>{name} <span class=\"status {status}\">{status}</span></h1>",
        name = text(&start["job_name"]),
        status = escape(status),
    )?;
    if end.is_null() {
        writeln!(
            out,
            "<p>The run ended unexpectedly. This page shows what was done up to then; the \
             action in progress at that moment may be missing.</p>"
        )?;
    }
    writeln!(out, "<table>")?;
    let mut line = |label: &str, value: String| {
        writeln!(out, "<tr><th>{label}<td class=p>{}</tr>", escape(&value))
    };
    if let Some(r) = end["reason"].as_str() {
        line("Reason", r.to_owned())?;
    }
    line("Source", shown_path(start, "source").unwrap_or_default())?;
    line("Target", shown_path(start, "target").unwrap_or_default())?;
    line(
        "Job file",
        shown_path(start, "job_file").unwrap_or_default(),
    )?;
    if let Some(s) = start["scan_text"].as_str() {
        line("Scan", s.to_owned())?;
    }
    if start["fast_mode"] == true
        && let Some(s) = start["target_scan"].as_str()
    {
        line("Fast mode", s.to_owned())?;
    }
    if let Some(s) = start["write_mode"].as_str() {
        line("Writing", s.to_owned())?;
    }
    let started = time(&start["started"]);
    if let Some(t) = started {
        line("Start", local(t))?;
    }
    match last_time {
        Some(t) if end.is_null() => line("Last entry", local(t))?,
        Some(t) => line("End", local(t))?,
        None => {}
    }
    if let Some(ms) = end["duration_ms"].as_u64() {
        let paused = end["paused_ms"].as_u64().unwrap_or(0);
        let secs = ms as f64 / 1000.0;
        let bytes = |key: &str| end["done"][key]["bytes"].as_u64().unwrap_or(0);
        let rate = (bytes("copy_new") + bytes("overwrite")) as f64
            / (ms.saturating_sub(paused) as f64 / 1000.0).max(0.001);
        line(
            "Duration",
            format!("{secs:.1} s, {}/s", human_bytes(rate as u64)),
        )?;
        if paused > 0 {
            line("Paused", format!("{:.1} s", paused as f64 / 1000.0))?;
        }
        let waited = end["waited_ms"].as_u64().unwrap_or(0);
        if waited > 0 {
            line("Target busy", format!("{:.1} s", waited as f64 / 1000.0))?;
        }
    }
    let verified = end["verified"].as_u64().unwrap_or(0);
    if verified > 0 {
        line(
            "Verified",
            format!("{verified} copies read again and compared"),
        )?;
    }
    if let Some(v) = versions {
        line("Versions", v.to_owned())?;
    }
    for n in start["notes"].as_array().into_iter().flatten() {
        line("Note", n.as_str().unwrap_or_default().to_owned())?;
    }
    if end["owner_skipped"] == true {
        line("Note", "the owner of some entries could not be kept".into())?;
    }
    writeln!(out, "</table>")?;

    writeln!(
        out,
        "<h2>Summary</h2>\n<table><tr><th><th class=n>Planned<th class=n>Done<th class=n>Size</tr>"
    )?;
    for (label, key, sized) in [
        ("Copied", "copy_new", true),
        ("Overwritten", "overwrite", true),
        ("Hard links created", "hard_link", false),
        ("Files deleted", "delete_file", true),
        ("Directories deleted", "delete_dir", false),
        ("Renamed", "rename_case", false),
        ("Directories created", "create_dir", false),
        ("Metadata updated", "update_meta", false),
        ("Directory times set", "set_dir_times", false),
    ] {
        let count = |v: &Value| v[key]["count"].as_u64();
        let planned = count(&start["planned"]).unwrap_or(0);
        if planned == 0 {
            continue;
        }
        let done = count(&end["done"]).map_or("?".to_owned(), |n| n.to_string());
        let size = end["done"][key]["bytes"].as_u64().filter(|_| sized);
        writeln!(
            out,
            "<tr><th>{label}<td class=n>{planned}<td class=n>{done}<td class=n>{}</tr>",
            size.map(human_bytes).unwrap_or_default()
        )?;
    }
    writeln!(out, "</table>")
}

fn section(out: &mut impl Write, s: &Section, jsonl: &Path) -> io::Result<()> {
    let open = if s.open { " open" } else { "" };
    writeln!(
        out,
        "<details{open}><summary>{} ({})</summary>\n<table>",
        s.title, s.count
    )?;
    for r in &s.rows {
        writeln!(out, "{r}")?;
    }
    writeln!(out, "</table>")?;
    let missing = s.count - s.rows.len() as u64;
    if missing > 0 {
        let name = jsonl.file_name().unwrap_or_default().to_string_lossy();
        writeln!(
            out,
            "<p><b>{missing} more entries</b>, see {}</p>",
            escape(&name)
        )?;
    }
    writeln!(out, "</details>")
}

fn row(v: &Value) -> String {
    if v["event"] == "hook" {
        return hook_row(v);
    }
    let mut path = shown_path(v, "path").unwrap_or_default();
    if let Some(from) = shown_path(v, "rename_from") {
        path = format!("{from} → {path}");
    }
    if let Some(to) = shown_path(v, "link_to") {
        path = format!("{path} = {to}");
    }
    if v["kind"] == "dir" {
        path.push('/');
    }
    let changed = matches!(v["action"].as_str(), Some("copy_new" | "overwrite"));
    if changed && let Some(to) = shown_path(v, "link_target") {
        path = format!("{path} → {to}");
    }
    let mut info = Vec::new();
    if let Some(m) = v["message"].as_str() {
        info.push(m.to_owned());
        if let Some(a) = v["action"].as_str() {
            info.push(format!("action: {}", a.replace('_', " ")));
        }
        if let Some(e) = v["errno"].as_i64() {
            info.push(format!("errno {e}"));
        }
    } else if v["event"] == "resumed" {
        info.push("continued".into());
    } else if v["kind"] == "file" {
        info.push(human_bytes(v["bytes"].as_u64().unwrap_or(0)));
    }
    if matches!(v["event"].as_str(), Some("paused" | "resumed" | "note"))
        && let Some(t) = time(&v["time"])
    {
        info.insert(0, local(t));
    }
    let reasons = v["reasons"].as_array().into_iter().flatten();
    let reasons: Vec<_> = reasons.filter_map(Value::as_str).collect();
    if !reasons.is_empty() {
        info.push(reasons.join(", ").replace('_', " "));
    }
    let info = escape(&info.join("; "));
    if path.is_empty() {
        format!("<tr><td colspan=2 class=p>{info}</tr>")
    } else {
        format!("<tr><td class=p>{}<td class=dim>{info}</tr>", escape(&path))
    }
}

fn hook_row(v: &Value) -> String {
    let text = |key: &str| escape(v[key].as_str().unwrap_or_default());
    let mut output = text("output");
    if v["shortened"] == true {
        output = format!("… (only the end)\n{output}");
    }
    format!(
        "<tr><td class=p>{}<td class=dim>{}: {}, {:.1} s<div class=p>{output}</div></tr>",
        text("command"),
        text("phase"),
        text("message"),
        v["duration_ms"].as_u64().unwrap_or(0) as f64 / 1000.0
    )
}

fn time(v: &Value) -> Option<Timestamp> {
    v.as_str()?.parse().ok()
}

fn local(t: Timestamp) -> String {
    t.to_zoned_datetime(TimeZone::system())
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}
