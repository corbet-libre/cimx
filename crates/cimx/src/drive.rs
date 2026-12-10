//! The mount's side: the declared tree as the root of the drive.
//!
//! Reading: the library is read whole and laid out at once, then kept for a freshness window; folder visits in that
//! time cost no request. A change the mount's poll sees, or the window running out, makes the next visit read it
//! again. The root's folders come from the declaration alone, so the root opens without the server.
//!
//! Writing: a file put into a folder is uploaded and gets exactly that folder's tags (fewer levels, fewer tags); in an
//! album folder it also joins the album. A duplicate gets the tags, or is refused, as the top folder declares. A folder
//! made in the tree is an album: it lives on this host until its first file places it. While the server cannot be
//! reached, the last layout answers (the declared folders, empty, when there is none), a file is kept in the outbox on
//! local storage and sent when the server is back, and folders are refused.
//! The files desktops leave beside pictures are taken and thrown away.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures_util::future::BoxFuture;
use immich_api::{Client, NewAlbum};
use immich_mount_core::immich::{source_error, ImmichSource};
use immich_mount_core::model::Asset;
use immich_mount_core::naming::clash_key;
use immich_mount_core::source::SourceError;
use immich_mount_core::tree::{ExtensionFolder, ExtensionListing, StoreError, Stored, TreeExtension};
use immich_mount_core::uploads::{UploadError, UploadTarget, Uploaded};
use serde::{Deserialize, Serialize};

use crate::declaration::{Declaration, DuplicateMode};
use crate::gallery::{read_library, to_asset};
use crate::layout::{build, pending_key, place_of, AlbumInfo, Layout, Library, Picture, Place, Target};

/// How long a read library is laid out from before it is read again.
const FRESHNESS: Duration = Duration::from_secs(10 * 60);

/// The extension the mount's tree is given for `layout.file`; `state` holds the empty albums and the outbox.
pub fn extension(declaration_file: &Path, client: Client, state: &Path) -> anyhow::Result<Arc<dyn TreeExtension>> {
    let declaration = Declaration::read(declaration_file)?;
    Ok(Arc::new(Drive::new(declaration, client, state)?))
}

/// The library laid out.
#[derive(Clone)]
struct Built {
    library: Library,
    layout: Layout,
}

/// An album made in the tree, empty so far, by the folder it was made in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingAlbum {
    parent: Vec<String>,
    name: String,
    made: DateTime<Utc>,
}

/// A file waiting in the outbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Waiting {
    path: Vec<String>,
    name: String,
    modified: DateTime<Utc>,
}

pub struct Drive {
    inner: Arc<Inner>,
}

struct Inner {
    declaration: Declaration,
    client: Client,
    uploader: ImmichSource,
    built: Mutex<Option<(Instant, Arc<Built>)>>,
    /// One read of the library at a time; visits during it wait for it.
    reading: tokio::sync::Mutex<()>,
    pending_file: PathBuf,
    pending: Mutex<Vec<PendingAlbum>>,
    /// Albums made from pending ones in this run, by parent path and name, so later files join them.
    made: Mutex<HashMap<(Vec<String>, String), String>>,
    /// One album made at a time, so two files arriving together make one album.
    making: tokio::sync::Mutex<()>,
    tag_ids: Mutex<HashMap<String, String>>,
    outbox: PathBuf,
    online: AtomicBool,
    draining: tokio::sync::Mutex<()>,
}

impl Drive {
    pub fn new(declaration: Declaration, client: Client, state: &Path) -> std::io::Result<Drive> {
        let outbox = state.join("outbox");
        std::fs::create_dir_all(outbox.join("failed"))?;
        let pending_file = state.join("pending-albums.json");
        let pending = std::fs::read(&pending_file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        Ok(Drive {
            inner: Arc::new(Inner {
                uploader: ImmichSource::new(client.clone()),
                declaration,
                client,
                built: Mutex::new(None),
                reading: tokio::sync::Mutex::new(()),
                pending_file,
                pending: Mutex::new(pending),
                made: Mutex::new(HashMap::new()),
                making: tokio::sync::Mutex::new(()),
                tag_ids: Mutex::new(HashMap::new()),
                outbox,
                online: AtomicBool::new(true),
                draining: tokio::sync::Mutex::new(()),
            }),
        })
    }

    /// Lay out `library` as if it had just been read (tests).
    #[cfg(test)]
    fn hold(&self, library: Library) {
        let layout = build(&self.inner.declaration, &library);
        *self.inner.built.lock().expect("layout lock") = Some((Instant::now(), Arc::new(Built { library, layout })));
    }

    /// Send what waits in the outbox; stops at the first file the server cannot be reached for.
    pub async fn drain(&self) -> usize {
        self.inner.drain().await
    }
}

/// Whether a file of this name is one desktops leave beside pictures: thrown away, never uploaded.
pub fn is_junk(name: &str) -> bool {
    name.starts_with("._") || ["desktop.ini", ".ds_store", "thumbs.db"].contains(&name.to_lowercase().as_str())
}

impl Inner {
    fn fresh(&self) -> Option<Arc<Built>> {
        let built = self.built.lock().expect("layout lock");
        built.as_ref().filter(|(at, _)| at.elapsed() < FRESHNESS).map(|(_, built)| built.clone())
    }

    async fn built(&self) -> Result<Arc<Built>, SourceError> {
        if let Some(built) = self.fresh() {
            return Ok(built);
        }
        let _turn = self.reading.lock().await;
        if let Some(built) = self.fresh() {
            return Ok(built);
        }
        let library = match read_library(&self.client, false).await.map_err(source_error) {
            Ok(library) => library,
            // Offline, the last layout still answers, however old; without one, the declared folders do, empty, so a
            // file can still be saved into them (it waits in the outbox).
            Err(SourceError::Offline(_) | SourceError::Busy) => {
                let last = self.built.lock().expect("layout lock").as_ref().map(|(_, built)| built.clone());
                return Ok(last.unwrap_or_else(|| Arc::new(Built { layout: build(&self.declaration, &Library::default()), library: Library::default() })));
            }
            Err(error) => return Err(error),
        };
        let layout = build(&self.declaration, &library);
        let built = Arc::new(Built { library, layout });
        *self.built.lock().expect("layout lock") = Some((Instant::now(), built.clone()));
        Ok(built)
    }

    async fn list(&self, path: &[String]) -> Result<ExtensionListing, SourceError> {
        if path.is_empty() {
            let root = build(&self.declaration, &Library::default());
            return Ok(ExtensionListing { folders: root.listings[path].folders.clone(), assets: Vec::new() });
        }
        let pending = self.pending.lock().expect("pending lock").clone();
        if let Some(name) = path.last().and_then(|part| part.strip_prefix("p:")) {
            let parent = &path[..path.len() - 1];
            return match pending.iter().any(|album| album.parent == parent && album.name == name) {
                true => Ok(ExtensionListing::default()),
                false => Err(SourceError::NotFound),
            };
        }
        let built = self.built().await?;
        let listing = built.layout.listings.get(path).ok_or(SourceError::NotFound)?;
        let mut folders = listing.folders.clone();
        folders.extend(pending.iter().filter(|album| album.parent == path).map(|album| ExtensionFolder {
            key: pending_key(&album.name),
            name: album.name.clone(),
            reserved: false,
            created_at: album.made,
        }));
        let assets = listing.assets.iter().map(|id| built.library.pictures[id].asset.clone()).collect();
        Ok(ExtensionListing { folders, assets })
    }

    fn make_folder(&self, path: &[String], name: &str) -> Result<String, StoreError> {
        if !self.online.load(Ordering::SeqCst) {
            return Err(StoreError::Source(SourceError::Offline("folders are made only while the server can be reached".into())));
        }
        let place = place_of(&self.declaration, path).ok_or(StoreError::NotHere)?;
        if place.target != Target::Folder || name.starts_with('.') || name.trim() != name || name.is_empty() {
            return Err(StoreError::NotHere);
        }
        let wanted = clash_key(name);
        let mut taken: Vec<String> = Vec::new();
        match self.fresh() {
            Some(built) => taken.extend(built.layout.listings.get(path).into_iter().flat_map(|listing| listing.folders.iter().map(|folder| folder.name.clone()))),
            None => taken.extend(build(&self.declaration, &Library::default()).listings.get(path).into_iter().flat_map(|listing| listing.folders.iter().map(|folder| folder.name.clone()))),
        }
        let mut pending = self.pending.lock().expect("pending lock");
        taken.extend(pending.iter().filter(|album| album.parent == path).map(|album| album.name.clone()));
        if taken.iter().any(|taken| clash_key(taken) == wanted) {
            return Err(StoreError::Exists);
        }
        pending.push(PendingAlbum { parent: path.to_vec(), name: name.to_owned(), made: Utc::now() });
        self.keep_pending(&pending).map_err(|error| StoreError::LocalFile(error.to_string()))?;
        Ok(pending_key(name))
    }

    fn keep_pending(&self, pending: &[PendingAlbum]) -> std::io::Result<()> {
        write_durably(&self.pending_file, &serde_json::to_vec_pretty(pending).expect("pending albums serialise"))
    }

    /// Upload and place a file; with `queue`, a file the server cannot be reached for waits in the outbox.
    async fn store(&self, path: &[String], file: &Path, name: &str, modified: DateTime<Utc>, queue: bool) -> Result<Stored, StoreError> {
        let place = place_of(&self.declaration, path).ok_or(StoreError::NotHere)?;
        let uploaded = match self.uploader.upload(file, name, modified).await {
            Ok(uploaded) => uploaded,
            Err(UploadError::Source(SourceError::Offline(reason))) => {
                self.online.store(false, Ordering::SeqCst);
                if !queue {
                    return Err(StoreError::Source(SourceError::Offline(reason)));
                }
                self.queue(path, file, name, modified).map_err(|error| StoreError::LocalFile(error.to_string()))?;
                return Ok(Stored::Queued);
            }
            Err(UploadError::Source(error)) => return Err(StoreError::Source(error)),
            Err(UploadError::TrashedDuplicate) => return Err(StoreError::Duplicate),
            Err(UploadError::Rejected(reason)) => return Err(StoreError::Rejected(reason)),
            Err(UploadError::LocalFile(reason)) => return Err(StoreError::LocalFile(reason)),
        };
        if !takes(place.folder.duplicates, &uploaded) {
            return Err(StoreError::Duplicate);
        }
        self.place(path, &place, uploaded.asset_id()).await.map_err(|error| StoreError::Source(source_error(error)))?;
        Ok(Stored::Placed)
    }

    /// Give the picture the place's tags and album, and show it in the layout at once.
    async fn place(&self, path: &[String], place: &Place<'_>, asset_id: &str) -> Result<(), immich_api::ApiError> {
        let ids = self.tag_ids(&place.tags).await?;
        self.client.tag_assets_with(&ids, &[asset_id.to_owned()]).await?;
        let album = match &place.target {
            Target::Folder => None,
            Target::Album(album_id) => {
                self.client.add_assets_to_album(album_id, &[asset_id.to_owned()]).await?;
                Some((album_id.clone(), None))
            }
            Target::Pending(name) => Some(self.join_pending(&path[..path.len() - 1], name, asset_id).await?),
        };
        let asset = to_asset(self.client.asset(asset_id).await?);
        self.show(asset, &place.tags, album);
        Ok(())
    }

    /// Put the picture into the album made from a pending one, making it with the picture if it is the first.
    async fn join_pending(&self, parent: &[String], name: &str, asset_id: &str) -> Result<(String, Option<AlbumInfo>), immich_api::ApiError> {
        let _turn = self.making.lock().await;
        let key = (parent.to_vec(), name.to_owned());
        let made = self.made.lock().expect("made lock").get(&key).cloned();
        if let Some(album_id) = made {
            self.client.add_assets_to_album(&album_id, &[asset_id.to_owned()]).await?;
            return Ok((album_id, None));
        }
        let album = self.client.create_album(&NewAlbum { name: name.to_owned(), asset_ids: vec![asset_id.to_owned()], ..NewAlbum::default() }).await?;
        self.made.lock().expect("made lock").insert(key, album.id.clone());
        let mut pending = self.pending.lock().expect("pending lock");
        pending.retain(|waiting| !(waiting.parent == parent && waiting.name == name));
        if let Err(error) = self.keep_pending(&pending) {
            log::warn!("could not write the empty albums down: {error}");
        }
        let info = AlbumInfo { id: album.id.clone(), name: album.name, created_at: album.created_at, foreign_owner: None, asset_ids: Vec::new() };
        Ok((album.id, Some(info)))
    }

    /// The ids of these tags, made where Immich lacks them (they are declared).
    async fn tag_ids(&self, tags: &[String]) -> Result<Vec<String>, immich_api::ApiError> {
        let known = |ids: &HashMap<String, String>| tags.iter().map(|tag| ids.get(tag).cloned()).collect::<Option<Vec<String>>>();
        if let Some(ids) = known(&self.tag_ids.lock().expect("tag lock")) {
            return Ok(ids);
        }
        let mut found: HashMap<String, String> = self.client.tags().await?.into_iter().map(|tag| (tag.value, tag.id)).collect();
        let missing: Vec<String> = tags.iter().filter(|tag| !found.contains_key(*tag)).cloned().collect();
        if !missing.is_empty() {
            found.extend(self.client.upsert_tags(&missing).await?.into_iter().map(|tag| (tag.value, tag.id)));
        }
        let mut ids = self.tag_ids.lock().expect("tag lock");
        *ids = found;
        known(&ids).ok_or_else(|| immich_api::ApiError::Protocol("a tag Immich made is not in its list".into()))
    }

    /// Show a picture just placed, without reading the library again.
    fn show(&self, asset: Asset, tags: &[String], album: Option<(String, Option<AlbumInfo>)>) {
        let mut built = self.built.lock().expect("layout lock");
        let Some((at, current)) = built.as_ref() else { return };
        let mut library = current.library.clone();
        let id = asset.id.clone();
        let picture = library.pictures.entry(id.clone()).or_insert_with(|| Picture { asset, tags: BTreeSet::new() });
        picture.tags.extend(tags.iter().cloned());
        if let Some((album_id, made)) = album {
            if let Some(made) = made {
                library.albums.push(made);
            }
            if let Some(album) = library.albums.iter_mut().find(|album| album.id == album_id) {
                if !album.asset_ids.contains(&id) {
                    album.asset_ids.push(id);
                }
            }
        }
        let layout = build(&self.declaration, &library);
        *built = Some((*at, Arc::new(Built { library, layout })));
    }

    /// Keep a file in the outbox: its bytes and what it is, both on disk before the writer is told it is saved.
    fn queue(&self, path: &[String], file: &Path, name: &str, modified: DateTime<Utc>) -> std::io::Result<()> {
        let stem = format!("{:020}", Utc::now().timestamp_nanos_opt().unwrap_or_default());
        let bytes = self.outbox.join(format!("{stem}.bytes"));
        std::fs::copy(file, &bytes)?;
        std::fs::File::open(&bytes)?.sync_all()?;
        let waiting = Waiting { path: path.to_vec(), name: name.to_owned(), modified };
        write_durably(&self.outbox.join(format!("{stem}.json")), &serde_json::to_vec(&waiting).expect("an outbox entry serialises"))
    }

    /// Send what waits, oldest first. A file the server takes leaves the outbox; one it refuses goes to `failed/`, kept.
    async fn drain(&self) -> usize {
        let _turn = self.draining.lock().await;
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&self.outbox)
            .map(|read| read.flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|extension| extension == "json")).collect())
            .unwrap_or_default();
        entries.sort();
        let mut sent = 0;
        for entry in entries {
            let bytes = entry.with_extension("bytes");
            let Some(waiting) = std::fs::read(&entry).ok().and_then(|text| serde_json::from_slice::<Waiting>(&text).ok()) else { continue };
            match self.store(&waiting.path, &bytes, &waiting.name, waiting.modified, false).await {
                Ok(_) => {
                    let _ = std::fs::remove_file(&entry);
                    let _ = std::fs::remove_file(&bytes);
                    sent += 1;
                }
                Err(StoreError::Source(SourceError::Offline(_) | SourceError::Busy)) => break,
                Err(error) => {
                    log::warn!("{} from the outbox was not taken: {error}; it is kept in {}", waiting.name, self.outbox.join("failed").display());
                    for file in [&entry, &bytes] {
                        if let Some(file_name) = file.file_name() {
                            let _ = std::fs::rename(file, self.outbox.join("failed").join(file_name));
                        }
                    }
                }
            }
        }
        if sent > 0 {
            log::info!("sent {sent} file(s) from the outbox");
        }
        sent
    }
}

/// Whether a folder in `mode` takes what the upload found: a duplicate only where duplicates add tags.
fn takes(mode: DuplicateMode, uploaded: &Uploaded) -> bool {
    !(mode == DuplicateMode::Refuse && matches!(uploaded, Uploaded::AlreadyInLibrary(_)))
}

/// Write a file through a temporary one and a rename, synced, so a crash leaves the old or the new content.
fn write_durably(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let part = path.with_extension("part");
    std::fs::write(&part, bytes)?;
    std::fs::File::open(&part)?.sync_all()?;
    std::fs::rename(&part, path)?;
    if let Some(parent) = path.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

impl TreeExtension for Drive {
    fn list<'a>(&'a self, path: &'a [String]) -> BoxFuture<'a, Result<ExtensionListing, SourceError>> {
        Box::pin(self.inner.list(path))
    }

    fn forget(&self) {
        *self.inner.built.lock().expect("layout lock") = None;
    }

    fn takes_files(&self, path: &[String]) -> bool {
        place_of(&self.inner.declaration, path).is_some()
    }

    fn swallows(&self, name: &str) -> bool {
        is_junk(name)
    }

    fn store<'a>(&'a self, path: &'a [String], file: &'a Path, name: &'a str, modified: DateTime<Utc>) -> BoxFuture<'a, Result<Stored, StoreError>> {
        Box::pin(self.inner.store(path, file, name, modified, true))
    }

    fn make_folder(&self, path: &[String], name: &str) -> Result<String, StoreError> {
        self.inner.make_folder(path, name)
    }

    fn connection(&self, online: bool) {
        self.inner.online.store(online, Ordering::SeqCst);
        if online {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                let inner = self.inner.clone();
                runtime.spawn(async move { inner.drain().await });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Picture;

    fn drive(state: &Path) -> Drive {
        let declaration = Declaration::parse(include_str!("../tests/example.toml")).unwrap();
        // Nothing answers on port 9: every request fails as offline at once.
        let client = Client::new("http://127.0.0.1:9", Some(immich_api::Credential::ApiKey("unused".into())), "cimx-tests").unwrap();
        Drive::new(declaration, client, state).unwrap()
    }

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn state() -> PathBuf {
        let directory = std::env::temp_dir().join(format!("cimx-drive-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&directory);
        directory
    }

    fn library_with_album(name: &str) -> Library {
        let now = Utc::now();
        let asset = Asset {
            id: "p1".into(),
            original_file_name: "one.jpg".into(),
            local_capture_time: now.naive_utc(),
            captured_at: now,
            uploaded_at: now,
            size: Some(1),
            city: None,
            country: None,
        };
        let picture = Picture { asset, tags: ["photos".to_string()].into_iter().collect() };
        let album = AlbumInfo { id: "al".into(), name: name.into(), created_at: Utc::now(), foreign_owner: None, asset_ids: vec!["p1".into()] };
        Library { pictures: [("p1".to_string(), picture)].into_iter().collect(), albums: vec![album] }
    }

    #[test]
    fn folders_that_take_files_and_names_that_are_swallowed() {
        let state = state();
        let drive = drive(&state);
        assert!(drive.takes_files(&path(&["f:screenshots", "t:laptop", "t:2026"])));
        assert!(drive.takes_files(&path(&["f:photos", "a:any"])));
        assert!(!drive.takes_files(&[]), "the root takes no files");
        for junk in ["desktop.ini", ".DS_Store", "Thumbs.db", "._IMG_1.JPG"] {
            assert!(drive.swallows(junk), "{junk}");
        }
        assert!(!drive.swallows("IMG_1.JPG"));
    }

    #[test]
    fn duplicates_add_tags_or_are_refused_as_declared() {
        let duplicate = Uploaded::AlreadyInLibrary("x".into());
        assert!(takes(DuplicateMode::Add, &duplicate));
        assert!(!takes(DuplicateMode::Refuse, &duplicate));
        assert!(takes(DuplicateMode::Refuse, &Uploaded::Created("x".into())));
        assert!(takes(DuplicateMode::Refuse, &Uploaded::Restored("x".into())), "a picture back from the trash is no duplicate in the library");
    }

    #[tokio::test]
    async fn a_folder_made_in_the_tree_is_an_album_that_waits_on_this_host() {
        let state = state();
        let drive = drive(&state);
        drive.hold(library_with_album("Trip"));
        assert_eq!(drive.make_folder(&path(&["f:photos"]), "Party"), Ok("p:Party".to_owned()));
        assert_eq!(drive.make_folder(&path(&["f:photos"]), "party"), Err(StoreError::Exists), "names clash without case");
        assert_eq!(drive.make_folder(&path(&["f:photos"]), "TRIP"), Err(StoreError::Exists), "an album is there");
        assert_eq!(drive.make_folder(&path(&["f:screenshots"]), "Laptop"), Err(StoreError::Exists), "a declared tag folder is there");
        assert_eq!(drive.make_folder(&[], "new"), Err(StoreError::NotHere), "top folders come from the declaration");
        assert_eq!(drive.make_folder(&path(&["f:photos", "p:Party"]), "inner"), Err(StoreError::NotHere), "no album in an album");
        assert_eq!(drive.make_folder(&path(&["f:photos"]), ".hidden"), Err(StoreError::NotHere));
        let listed = drive.list(&path(&["f:photos"])).await.unwrap();
        assert_eq!(listed.folders.iter().map(|folder| folder.name.as_str()).collect::<Vec<_>>(), ["family", "travel", "2025", "2026", "Trip", "Party"]);
        assert!(drive.list(&path(&["f:photos", "p:Party"])).await.unwrap().folders.is_empty());
        // Kept on this host across a restart.
        let again = self::drive(&state);
        again.hold(Library::default());
        assert!(again.list(&path(&["f:photos"])).await.unwrap().folders.iter().any(|folder| folder.key == "p:Party"));
        again.connection(false);
        assert!(matches!(again.make_folder(&path(&["f:photos"]), "Later"), Err(StoreError::Source(SourceError::Offline(_)))));
    }

    #[tokio::test]
    async fn a_save_while_offline_waits_in_the_outbox_and_stays_there_while_offline() {
        let state = state();
        let drive = drive(&state);
        let file = state.join("shot.png");
        std::fs::write(&file, b"not really a png").unwrap();
        let folder = path(&["f:screenshots", "t:laptop", "t:2026"]);
        let stored = drive.store(&folder, &file, "shot.png", Utc::now()).await;
        assert_eq!(stored, Ok(Stored::Queued));
        let waiting: Vec<String> = std::fs::read_dir(state.join("outbox")).unwrap().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(waiting.iter().filter(|name| name.ends_with(".bytes")).count(), 1);
        let entry = waiting.iter().find(|name| name.ends_with(".json")).unwrap();
        let kept: Waiting = serde_json::from_slice(&std::fs::read(state.join("outbox").join(entry)).unwrap()).unwrap();
        assert_eq!((kept.path, kept.name), (folder, "shot.png".to_owned()));
        assert_eq!(drive.drain().await, 0, "still offline: nothing sent, nothing lost");
        assert_eq!(std::fs::read_dir(state.join("outbox")).unwrap().count(), 3, "both files and failed/ remain");
        assert_eq!(drive.store(&[], &file, "shot.png", Utc::now()).await, Err(StoreError::NotHere));
    }
}
