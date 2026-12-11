//! The proof that a folder of pictures kept the old way can go: every picture or video in it is in the Gallery, by
//! its checksum (the bytes, whatever the name). Reads only: files are hashed locally, the Gallery is asked in batches
//! (`POST /assets/bulk-upload-check`), nothing is uploaded or changed.
//!
//! A file in the trash counts as not kept (the trash empties itself). Files the Gallery cannot hold (sources, project
//! files, documents) are listed apart: they leave the pictures tree for a repository, they are no reason to keep it.
//! The junk desktops leave beside pictures is not counted.

use std::path::{Path, PathBuf};

use immich_api::{Sha1Checksum, UploadCheck};
use immich_mount_core::uploads::MediaTypes;
use serde::Serialize;

/// Checksums asked per request.
const BATCH: usize = 500;

/// What the Gallery holds of a folder.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Proof {
    /// Pictures and videos found.
    pub media: usize,
    /// Of them, in the Gallery and not in its trash.
    pub kept: usize,
    /// In the Gallery's trash only.
    pub trashed: Vec<PathBuf>,
    /// Not in the Gallery.
    pub missing: Vec<PathBuf>,
    /// Refused by the Gallery when asked (an unsupported format), with its reason.
    pub refused: Vec<(PathBuf, String)>,
    /// Files that are no picture or video.
    pub not_media: Vec<PathBuf>,
    /// Files that could not be read.
    pub unreadable: Vec<(PathBuf, String)>,
}

impl Proof {
    /// Whether every picture and video is kept (the folder may go, once its other files have a place).
    pub fn complete(&self) -> bool {
        self.media == self.kept && self.unreadable.is_empty()
    }
}

/// The regular files below `root`, in a stable order; links are not followed.
pub fn files(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                found.push(entry.path());
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Sort the files into pictures and the rest.
pub fn sort(files: Vec<PathBuf>, media: &MediaTypes) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let name = |path: &PathBuf| path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let files: Vec<PathBuf> = files.into_iter().filter(|path| !crate::drive::is_junk(&name(path))).collect();
    files.into_iter().partition(|path| media.accepts(&name(path)))
}

/// Prove what the Gallery holds of the folder `root`.
pub async fn prove(client: &immich_api::Client, root: &Path) -> anyhow::Result<Proof> {
    let (pictures, not_media) = sort(files(root)?, &MediaTypes::default());
    let mut proof = Proof { media: pictures.len(), not_media, ..Proof::default() };
    let mut hashed: Vec<(PathBuf, String)> = Vec::new();
    for path in pictures {
        match Sha1Checksum::of_file(&path).await {
            Ok(checksum) => hashed.push((path, checksum.to_hex())),
            Err(error) => proof.unreadable.push((path, error.to_string())),
        }
    }
    for batch in hashed.chunks(BATCH) {
        let checksums: Vec<String> = batch.iter().map(|(_, checksum)| checksum.clone()).collect();
        for ((path, _), check) in batch.iter().zip(client.bulk_upload_check(&checksums).await?) {
            match check {
                UploadCheck::Duplicate { trashed: false, .. } => proof.kept += 1,
                UploadCheck::Duplicate { trashed: true, .. } => proof.trashed.push(path.clone()),
                UploadCheck::Accept => proof.missing.push(path.clone()),
                UploadCheck::Reject { reason } => proof.refused.push((path.clone(), reason)),
            }
        }
    }
    Ok(proof)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_found_below_the_root_and_sorted_into_pictures_junk_and_the_rest() {
        let root = std::env::temp_dir().join(format!("cimx-retire-{}", std::process::id()));
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        for name in ["a/one.JPG", "a/b/two.mp4", "a/notes.txt", "a/Thumbs.db", "a/b/._three.png", "project.psd.blend"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        let (pictures, rest) = sort(files(&root).unwrap(), &MediaTypes::default());
        let relative = |paths: Vec<PathBuf>| paths.into_iter().map(|path| path.strip_prefix(&root).unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(relative(pictures), ["a/b/two.mp4", "a/one.JPG"]);
        assert_eq!(relative(rest), ["a/notes.txt", "project.psd.blend"]);
        std::fs::remove_dir_all(&root).unwrap();
        let complete = Proof { media: 2, kept: 2, ..Proof::default() };
        assert!(complete.complete());
        assert!(!Proof { media: 2, kept: 1, missing: vec![PathBuf::from("x.jpg")], ..Proof::default() }.complete());
    }
}
