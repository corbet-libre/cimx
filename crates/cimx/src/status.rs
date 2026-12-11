//! `cimx status`: the drive's state as one JSON object with stable field names, for a reporter that hands it on to the
//! observability system. Fields that cannot be known yet are `null`, never left out.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::layout::Finding;

/// The version of this object's shape: a field is only ever added; a change of meaning is a new version.
pub const SCHEMA: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    pub schema: u32,
    /// Whether the drive is mounted at the mount point given; `null` without one.
    pub mounted: Option<bool>,
    /// Whether the server answers; `null` without a server.
    pub online: Option<bool>,
    /// Saves waiting in the outbox for the server.
    pub outbox_waiting: usize,
    /// Saves the server refused when the outbox was sent (kept in `outbox/failed/`).
    pub outbox_failed: usize,
    /// Files that were not uploaded and are kept for the user (the drive's not-uploaded folder).
    pub uploads_failed: usize,
    /// File renames waiting to be carried out (none until renaming exists).
    pub renames_in_flight: usize,
    /// Albums made in the tree that wait on this host for their first picture.
    pub pending_albums: usize,
    /// The hunt's counts by fault (`untagged`, `gap`, `album-unplaced`, ...); `null` unless asked for.
    pub hunt: Option<BTreeMap<String, usize>>,
    /// The describing step's units (Neurons) used today, by the meter's ledger in the state folder, and its ceiling
    /// (with the declaration).
    pub describe_units_used: Option<f64>,
    pub describe_units_ceiling: Option<f64>,
    /// Pictures not described yet (with `--hunt`).
    pub describe_pictures_waiting: Option<usize>,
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

/// What the drive's folders say: its state folder (outbox, empty albums), its not-uploaded folder and its mount.
pub fn local(state: &Path, not_uploaded: &Path, mount_point: Option<&Path>) -> Status {
    let pending: Vec<serde_json::Value> =
        std::fs::read(state.join("pending-albums.json")).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let outbox_failed = count_files(&state.join("outbox/failed"), ".json");
    Status {
        schema: SCHEMA,
        mounted: mount_point.map(is_mounted),
        online: None,
        outbox_waiting: count_files(&state.join("outbox"), ".json"),
        outbox_failed,
        uploads_failed: count_tree(not_uploaded),
        renames_in_flight: 0,
        pending_albums: pending.len(),
        hunt: None,
        describe_units_used: Some(crate::meter::Meter::new(state, 0.0).used_today()),
        describe_units_ceiling: None,
        describe_pictures_waiting: None,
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
        let status = local(&state, &kept, Some(&base));
        assert_eq!((status.outbox_waiting, status.outbox_failed, status.uploads_failed, status.pending_albums), (2, 1, 1, 1));
        assert_eq!(status.mounted, Some(false));
        let text = serde_json::to_value(&status).unwrap();
        for field in ["schema", "mounted", "online", "outbox_waiting", "outbox_failed", "uploads_failed", "renames_in_flight", "pending_albums", "hunt", "describe_units_used", "describe_units_ceiling", "describe_pictures_waiting"] {
            assert!(text.get(field).is_some(), "{field} is always there");
        }
    }
}
