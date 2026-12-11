//! `cimx status`: the drive's state as one JSON object with stable field names, for a reporter that hands it on to the
//! observability system. Fields that cannot be known are `null`, never left out. The same state is also rendered as
//! Prometheus text (`cimx status --prom`), where a field that is `null` is left out; the drive and the helper write
//! that text to `cimx.prom` in their state folders whenever their state changes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::layout::Finding;

/// The version of this object's shape: a field is only ever added; a change of meaning is a new version. Version 2:
/// `renames_in_flight` counts the unfinished rename journals of the folder given, and is `null` without one (version 1
/// always said 0).
pub const SCHEMA: u32 = 2;

/// The file the drive and the helper write their state to, as Prometheus text, in their state folders.
pub const PROMETHEUS_FILE: &str = "cimx.prom";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    pub schema: u32,
    /// Whether the drive is mounted at the mount point given; `null` without one.
    pub mounted: Option<bool>,
    /// Whether the server answers; `null` without a server.
    pub online: Option<bool>,
    /// Saves waiting in the outbox for the server.
    pub outbox_waiting: Option<usize>,
    /// Saves the server refused when the outbox was sent (kept in `outbox/failed/`).
    pub outbox_failed: Option<usize>,
    /// Files that were not uploaded and are kept for the user (the drive's not-uploaded folder).
    pub uploads_failed: Option<usize>,
    /// File renames not finished, by the journals in a rename state folder (`--renames`); `null` without one.
    pub renames_in_flight: Option<usize>,
    /// Albums made in the tree that wait on this host for their first picture.
    pub pending_albums: Option<usize>,
    /// The hunt's counts by fault (`untagged`, `gap`, `album-unplaced`, ...); `null` unless asked for.
    pub hunt: Option<BTreeMap<String, usize>>,
    /// The describing step's units (Neurons) used today, by the meter's ledger in the state folder, and its ceiling
    /// (with the declaration).
    pub describe_units_used: Option<f64>,
    pub describe_units_ceiling: Option<f64>,
    /// Pictures not described yet (with `--hunt`).
    pub describe_pictures_waiting: Option<usize>,
}

/// Nothing known: every field but the version is `null`.
impl Default for Status {
    fn default() -> Status {
        Status {
            schema: SCHEMA,
            mounted: None,
            online: None,
            outbox_waiting: None,
            outbox_failed: None,
            uploads_failed: None,
            renames_in_flight: None,
            pending_albums: None,
            hunt: None,
            describe_units_used: None,
            describe_units_ceiling: None,
            describe_pictures_waiting: None,
        }
    }
}

/// One series in Prometheus text: its help, its type, and its samples as (label, value), the label being a name and a
/// value.
fn gauge(text: &mut String, name: &str, help: &str, samples: &[(Option<(&str, &str)>, String)]) {
    text.push_str(&format!("# HELP {name} {help}\n# TYPE {name} gauge\n"));
    for (label, value) in samples {
        match label {
            Some((key, label)) => {
                let escaped = label.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
                text.push_str(&format!("{name}{{{key}=\"{escaped}\"}} {value}\n"));
            }
            None => text.push_str(&format!("{name} {value}\n")),
        }
    }
}

/// A series of one sample without a label, left out when the value is not known.
fn single(text: &mut String, name: &str, help: &str, value: Option<impl ToString>) {
    if let Some(value) = value {
        gauge(text, name, help, &[(None, value.to_string())]);
    }
}

impl Status {
    /// The state as Prometheus text: one gauge per field, each with its help and type; a field that is `null` is left
    /// out, and the hunt's counts are one series per fault.
    pub fn prometheus(&self) -> String {
        let mut text = String::new();
        let flag = |value: Option<bool>| value.map(u8::from);
        single(&mut text, "cimx_drive_mounted", "Whether the drive is mounted (1) or not (0).", flag(self.mounted));
        single(&mut text, "cimx_drive_online", "Whether the server answers (1) or not (0).", flag(self.online));
        single(&mut text, "cimx_outbox_waiting", "Saves waiting in the outbox for the server.", self.outbox_waiting);
        single(&mut text, "cimx_outbox_failed", "Saves the server refused when the outbox was sent, kept in outbox/failed.", self.outbox_failed);
        single(&mut text, "cimx_uploads_failed", "Files that were not uploaded and are kept for the user.", self.uploads_failed);
        single(&mut text, "cimx_renames_in_flight", "File renames started and not finished, by their journals.", self.renames_in_flight);
        single(&mut text, "cimx_pending_albums", "Albums made in the tree that wait on this host for their first picture.", self.pending_albums);
        if let Some(hunt) = &self.hunt {
            let samples: Vec<_> = hunt.iter().map(|(fault, found)| (Some(("fault", fault.as_str())), found.to_string())).collect();
            gauge(&mut text, "cimx_hunt_findings", "Pictures and albums the hunt lists, by fault.", &samples);
        }
        single(&mut text, "cimx_describe_units_used", "Units the describing step used today, by the meter's ledger.", self.describe_units_used);
        single(&mut text, "cimx_describe_units_ceiling", "Units the describing step may use in a day.", self.describe_units_ceiling);
        single(&mut text, "cimx_describe_pictures_waiting", "Pictures that are not described yet.", self.describe_pictures_waiting);
        text
    }
}

/// Write the state as Prometheus text to `cimx.prom` in `directory`: through a temporary file and a rename, so a
/// reader never sees half of it.
pub fn write_prometheus(directory: &Path, status: &Status) -> std::io::Result<()> {
    let part = directory.join(format!("{PROMETHEUS_FILE}.{}.part", std::process::id()));
    std::fs::write(&part, status.prometheus())?;
    std::fs::rename(&part, directory.join(PROMETHEUS_FILE)).inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })
}

/// The drive's data folder: `$XDG_DATA_HOME/immich-mount`, else `~/.local/share/immich-mount`.
pub fn data_directory() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"));
    base.join("immich-mount")
}

/// The name of a server's account folder, as the drive names it: `host-port`.
pub fn account_name(host: Option<&str>, port: Option<u16>) -> String {
    let host = host.unwrap_or("server");
    let name = match port {
        Some(port) => format!("{host}-{port}"),
        None => host.to_owned(),
    };
    name.chars().map(|character| if character.is_ascii_alphanumeric() || ".-".contains(character) { character } else { '_' }).collect()
}

fn count_files(directory: &Path, suffix: &str) -> usize {
    std::fs::read_dir(directory)
        .map(|entries| entries.flatten().filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()) && entry.file_name().to_string_lossy().ends_with(suffix)).count())
        .unwrap_or(0)
}

fn count_tree(directory: &Path) -> usize {
    std::fs::read_dir(directory)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| match entry.file_type() {
                    Ok(kind) if kind.is_dir() => count_tree(&entry.path()),
                    Ok(kind) if kind.is_file() => 1,
                    _ => 0,
                })
                .sum()
        })
        .unwrap_or(0)
}

/// Whether something is mounted at `mount_point` (Linux: `/proc/self/mounts`).
fn is_mounted(mount_point: &Path) -> bool {
    let wanted = std::fs::canonicalize(mount_point).unwrap_or_else(|_| mount_point.to_path_buf());
    std::fs::read_to_string("/proc/self/mounts")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split(' ').nth(1))
        .any(|point| Path::new(&point.replace("\\040", " ")) == wanted)
}

/// The journals of a rename state folder that are not finished.
fn renames_unfinished(renames: &Path) -> usize {
    crate::rename::unfinished(renames).len()
}

/// What the helper's describing state folder says: the meter's ledger against its ceiling, and the renames it left
/// unfinished (in the rename state folder, when it has one).
pub fn describing(state: &Path, ceiling: f64, renames: Option<&Path>) -> Status {
    let meter = crate::meter::Meter::new(state, ceiling);
    Status {
        describe_units_used: Some(meter.used_today()),
        describe_units_ceiling: Some(meter.ceiling()),
        renames_in_flight: renames.map(renames_unfinished),
        ..Status::default()
    }
}

/// What the drive's folders say: its state folder (outbox, empty albums), its not-uploaded folder, its mount and,
/// when given, a rename state folder.
pub fn local(state: &Path, not_uploaded: &Path, mount_point: Option<&Path>, renames: Option<&Path>) -> Status {
    let pending: Vec<serde_json::Value> =
        std::fs::read(state.join("pending-albums.json")).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let outbox_failed = count_files(&state.join("outbox/failed"), ".json");
    Status {
        schema: SCHEMA,
        mounted: mount_point.map(is_mounted),
        online: None,
        outbox_waiting: Some(count_files(&state.join("outbox"), ".json")),
        outbox_failed: Some(outbox_failed),
        uploads_failed: Some(count_tree(not_uploaded)),
        renames_in_flight: renames.map(renames_unfinished),
        pending_albums: Some(pending.len()),
        describe_units_used: Some(crate::meter::Meter::new(state, 0.0).used_today()),
        ..Status::default()
    }
}

/// The hunt's findings counted by fault.
pub fn hunt_counts(findings: &[Finding]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for finding in findings {
        let fault = serde_json::to_value(finding).ok().and_then(|value| value["fault"].as_str().map(str::to_owned)).unwrap_or_default();
        *counts.entry(fault).or_insert(0) += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_folders_are_named_as_the_drive_names_them() {
        assert_eq!(account_name(Some("photos.example.org"), Some(443)), "photos.example.org-443");
        assert_eq!(account_name(Some("192.168.1.20"), Some(2283)), "192.168.1.20-2283");
    }

    #[test]
    fn the_local_state_is_counted_from_the_drive_folders() {
        let base = std::env::temp_dir().join(format!("cimx-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (state, kept) = (base.join("state"), base.join("not-uploaded"));
        std::fs::create_dir_all(state.join("outbox/failed")).unwrap();
        std::fs::create_dir_all(kept.join("Trip")).unwrap();
        for file in ["outbox/1.json", "outbox/1.bytes", "outbox/2.json", "outbox/failed/3.json"] {
            std::fs::write(state.join(file), b"{}").unwrap();
        }
        std::fs::write(kept.join("Trip/a.jpg"), b"x").unwrap();
        std::fs::write(state.join("pending-albums.json"), br#"[{"parent":["f:photos"],"name":"Party","made":"2026-01-01T00:00:00Z"}]"#).unwrap();
        let status = local(&state, &kept, Some(&base), None);
        assert_eq!((status.outbox_waiting, status.outbox_failed, status.uploads_failed, status.pending_albums), (Some(2), Some(1), Some(1), Some(1)));
        assert_eq!(status.mounted, Some(false));
        assert_eq!(status.renames_in_flight, None, "without a rename state folder the count is not known");
        let text = serde_json::to_value(&status).unwrap();
        for field in ["schema", "mounted", "online", "outbox_waiting", "outbox_failed", "uploads_failed", "renames_in_flight", "pending_albums", "hunt", "describe_units_used", "describe_units_ceiling", "describe_pictures_waiting"] {
            assert!(text.get(field).is_some(), "{field} is always there");
        }
        assert!(text["renames_in_flight"].is_null());
    }

    #[test]
    fn unfinished_renames_are_counted_from_the_rename_state_folder() {
        use crate::rename::{Journal, Snapshot, Step};
        let base = std::env::temp_dir().join(format!("cimx-status-renames-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("renames")).unwrap();
        for (old_id, step) in [("a", Step::Held), ("b", Step::Uploaded), ("c", Step::Done)] {
            let journal = Journal { old_id: old_id.into(), new_name: "new.jpg".into(), step, snapshot: Snapshot::default(), new_id: None };
            std::fs::write(base.join(format!("renames/{old_id}.json")), serde_json::to_vec(&journal).unwrap()).unwrap();
        }
        let status = local(&base, &base.join("none"), None, Some(&base));
        assert_eq!(status.renames_in_flight, Some(2), "a finished journal does not count");
        assert!(serde_json::to_value(&status).unwrap()["renames_in_flight"] == 2);
        assert_eq!(local(&base, &base.join("none"), None, Some(&base.join("elsewhere"))).renames_in_flight, Some(0), "a folder with no journals has none");
        assert_eq!(describing(&base, 100.0, Some(&base)).renames_in_flight, Some(2));
    }

    #[test]
    fn prometheus_text_has_a_help_and_a_type_for_each_series_and_leaves_out_what_is_not_known() {
        let nothing = Status::default().prometheus();
        assert_eq!(nothing, "", "a status that knows nothing says nothing");
        let status = Status {
            mounted: Some(true),
            online: Some(false),
            outbox_waiting: Some(3),
            outbox_failed: Some(1),
            uploads_failed: Some(0),
            renames_in_flight: Some(2),
            pending_albums: Some(4),
            hunt: Some([("untagged".to_owned(), 5), ("album-unplaced".to_owned(), 1)].into_iter().collect()),
            describe_units_used: Some(12.5),
            describe_units_ceiling: Some(2000.0),
            describe_pictures_waiting: Some(7),
            ..Status::default()
        };
        let text = status.prometheus();
        for sample in [
            "cimx_drive_mounted 1",
            "cimx_drive_online 0",
            "cimx_outbox_waiting 3",
            "cimx_outbox_failed 1",
            "cimx_uploads_failed 0",
            "cimx_renames_in_flight 2",
            "cimx_pending_albums 4",
            "cimx_hunt_findings{fault=\"album-unplaced\"} 1",
            "cimx_hunt_findings{fault=\"untagged\"} 5",
            "cimx_describe_units_used 12.5",
            "cimx_describe_units_ceiling 2000",
            "cimx_describe_pictures_waiting 7",
        ] {
            assert!(text.lines().any(|line| line == sample), "{sample} is missing from:\n{text}");
        }
        let series: Vec<&str> = text.lines().filter_map(|line| line.strip_prefix("# TYPE ")).collect();
        assert_eq!(series.len(), 11, "one series each, the hunt's faults sharing one");
        for line in &series {
            assert!(line.ends_with(" gauge"), "{line}");
            let name = line.trim_end_matches(" gauge");
            assert!(text.lines().any(|line| line.starts_with(&format!("# HELP {name} "))), "{name} has no help");
        }
        // Only what is known is written.
        let partial = Status { online: Some(true), outbox_waiting: Some(0), hunt: Some(BTreeMap::new()), ..Status::default() }.prometheus();
        assert!(partial.contains("cimx_drive_online 1\n") && partial.contains("cimx_outbox_waiting 0\n"));
        assert!(partial.contains("# TYPE cimx_hunt_findings gauge\n") && !partial.contains("cimx_hunt_findings{"), "a hunt with no findings has the series and no sample");
        for left_out in ["cimx_drive_mounted", "cimx_outbox_failed", "cimx_uploads_failed", "cimx_renames_in_flight", "cimx_pending_albums", "cimx_describe"] {
            assert!(!partial.contains(left_out), "{left_out} is null and left out");
        }
        // A fault's name is escaped as a label value.
        let odd = Status { hunt: Some([("a\"b\\c\nd".to_owned(), 1)].into_iter().collect()), ..Status::default() }.prometheus();
        assert!(odd.contains("cimx_hunt_findings{fault=\"a\\\"b\\\\c\\nd\"} 1\n"), "{odd}");
    }

    #[test]
    fn the_text_is_written_through_a_temporary_file_and_replaces_the_old_one() {
        let directory = std::env::temp_dir().join(format!("cimx-status-prom-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        write_prometheus(&directory, &Status { outbox_waiting: Some(1), ..Status::default() }).unwrap();
        write_prometheus(&directory, &Status { outbox_waiting: Some(2), ..Status::default() }).unwrap();
        let names: Vec<_> = std::fs::read_dir(&directory).unwrap().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, [PROMETHEUS_FILE], "no temporary file is left");
        assert!(std::fs::read_to_string(directory.join(PROMETHEUS_FILE)).unwrap().contains("cimx_outbox_waiting 2\n"));
    }
}
