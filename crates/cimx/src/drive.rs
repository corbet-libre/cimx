//! The mount's side: the declared tree as the root of the drive.
//!
//! Reading: the library is read whole and laid out at once, then kept for a freshness window; folder visits in that
//! time cost no request. A change the mount's poll sees, or the window running out, makes the next visit start a read
//! in the background (one at a time) and wait a moment for it ([`LISTING_WAIT`]); past that the layout held answers,
//! however old, or with none the declared folders, empty, so a visit never waits on the whole library. A read that
//! ends later tells the mount, which drops the listings it answered from the older layout. The root's folders come
//! from the declaration alone, so the root opens without the server. A declared folder whose tag Immich does not have
//! yet is empty and takes files: the tag is made with the first one saved there (or by `cimx apply`).
//!
//! Writing: a file put into a folder is uploaded and gets exactly that folder's tags (fewer levels, fewer tags); in an
//! album folder it also joins the album. A duplicate gets the tags, or is refused, as the top folder declares. A folder
//! made in the tree is an album: it lives on this host until its first file places it.
//!
//! Offline: the library last read is kept in the state folder (`layout-cache.json`) and loaded at start, so the last
//! layout answers however long ago it was read, also after a restart (the declared folders, empty, when there is none).
//! A file is kept in the outbox on local storage and sent when the server is back, oldest first. Anything that needs
//! the server (making a folder, deleting, moving or renaming) is refused at once with the reason.
//!
//! Observability: whenever its state changes (the connection, the outbox, the empty albums) the drive writes its state
//! as Prometheus text to `cimx.prom` in the state folder ([`crate::status`]).
//! The files desktops leave beside pictures are taken and thrown away.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures_util::future::BoxFuture;
use immich_api::{AlbumChanges, Client, NewAlbum, TagChanges};
use immich_mount_core::immich::{source_error, ImmichSource};
use immich_mount_core::model::Asset;
use immich_mount_core::naming::clash_key;
use immich_mount_core::source::SourceError;
use immich_mount_core::tree::{ExtensionFolder, ExtensionListing, StoreError, Stored, TreeExtension};
use immich_mount_core::uploads::{UploadError, UploadTarget, Uploaded};
use serde::{Deserialize, Serialize};

use crate::declaration::{Declaration, DeleteMode, DuplicateMode};
use crate::gallery::{read_library, to_asset};
use crate::layout::{
    build, folder_removal, pending_key, pictures_under, place_of, shown_path, stack_folder_name, tag_key, tag_removal, tag_swap, AlbumInfo, Layout, Library, Picture,
    Place, Plan, StackInfo, Target,
};

/// How long a tag change waits at most for the Gallery's metadata and sidecar jobs.
const METADATA_WAIT: Duration = Duration::from_secs(120);

/// How long a read library is laid out from before it is read again.
const FRESHNESS: Duration = Duration::from_secs(10 * 60);

/// How long a folder visit that starts a read of the library waits for it before the layout held answers. Reading a
/// large library from afar takes longer than a program waits for a folder (the mount gives a listing 10 s), so the
/// read goes on in the background and the next visit shows what it brought.
const LISTING_WAIT: Duration = Duration::from_secs(2);

/// A read taking longer than this is logged at `info`, with its size.
const SLOW_READ: Duration = Duration::from_secs(5);

/// A change made to the held library in place (after a write), kept while a read runs and replayed onto what it
/// brings, which may have been read before the change. Every change can be applied twice to the same effect.
type Change = Arc<dyn Fn(&mut Library) + Send + Sync>;

/// The extension the mount's tree is given for `layout.file`; `state` holds the empty albums and the outbox.
pub fn extension(declaration_file: &Path, client: Client, state: &Path, renamer: Option<String>) -> anyhow::Result<Arc<dyn TreeExtension>> {
    let declaration = Declaration::read(declaration_file)?;
    let drive = Drive::new(declaration, client, state)?;
    if let Some(address) = renamer.filter(|address| !address.is_empty()) {
        let _ = drive.inner.renamer.set(address);
    }
    Ok(Arc::new(drive))
}

/// The library laid out.
#[derive(Clone)]
struct Built {
    library: Library,
    layout: Layout,
}

/// The layout held, and when it was read: `None` when it came from disk or is known to be out of date.
struct Held {
    built: Arc<Built>,
    read_at: Option<Instant>,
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
    /// The declaration as written.
    declared: Declaration,
    /// The declaration with the tags renamed in Immich since, followed by their ids.
    effective: Mutex<Arc<Declaration>>,
    /// The id of each declared tag, as first seen in Immich: a renamed tag is still known by it.
    known: Mutex<BTreeMap<String, String>>,
    state: PathBuf,
    client: Client,
    /// The helper that renames pictures for real (`layout.renamer`); without it a new file name is refused.
    renamer: OnceLock<String>,
    uploader: ImmichSource,
    /// The layout that answers: the library last read, from the server in this run or else from `layout-cache.json`,
    /// with the changes made since.
    built: Mutex<Option<Held>>,
    /// Whether a read of the library runs now; there is never more than one.
    reading: AtomicBool,
    /// Whether a visit has waited for a read already: with nothing held, only the first one waits.
    waited: AtomicBool,
    /// Whether a read has landed in this run (the first is logged at `info`).
    landed: AtomicBool,
    /// Set when what was read went out of date while a read ran: what it brings is out of date at once.
    read_again: AtomicBool,
    /// Counts the reads that ended, well or not, so a visit can wait a moment for the one it started.
    reads: tokio::sync::watch::Sender<u64>,
    /// The changes made to the held library while a read runs, replayed onto what it brings.
    during_read: Mutex<Option<Vec<Change>>>,
    /// Told when a read brought a newer layout, so the mount drops the listings it answered from the older one.
    laid_out: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// The drive itself, for the read it starts in the background.
    me: Weak<Inner>,
    pending_file: PathBuf,
    pending: Mutex<Vec<PendingAlbum>>,
    /// Albums made from pending ones in this run, by parent path and name, so later files join them.
    made: Mutex<HashMap<(Vec<String>, String), String>>,
    /// One album made at a time, so two files arriving together make one album.
    making: tokio::sync::Mutex<()>,
    tag_ids: Mutex<HashMap<String, String>>,
    /// Pictures a file being written replaces, by folder path and shown name, as the mount saw them when the writer
    /// opened the file (its shown name may carry a clash marker the original name lacks).
    replacing: Mutex<HashMap<(Vec<String>, String), String>>,
    outbox: PathBuf,
    online: AtomicBool,
    draining: tokio::sync::Mutex<()>,
    /// Where the library last read is kept on disk (`layout-cache.json`).
    layout_cache: PathBuf,
    /// The folder of the files that were not uploaded, as `cimx status` counts them.
    not_uploaded: Mutex<PathBuf>,
    /// One writer of `cimx.prom` at a time, so the file is always the latest state.
    prom: Mutex<()>,
    /// The hunt's counts by fault from the library last laid out (`None` before the first read). The drive reads only
    /// the pictures that carry a tag, so `untagged` is not among them; `cimx status --hunt` counts that one.
    hunt: Mutex<Option<std::collections::BTreeMap<String, usize>>>,
}

impl Drive {
    pub fn new(declaration: Declaration, client: Client, state: &Path) -> std::io::Result<Drive> {
        let outbox = state.join("outbox");
        std::fs::create_dir_all(outbox.join("failed"))?;
        let pending_file = state.join("pending-albums.json");
        let pending = std::fs::read(&pending_file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        let inner = Arc::new_cyclic(|me| Inner {
            uploader: ImmichSource::new(client.clone()),
            effective: Mutex::new(Arc::new(declaration.clone())),
            known: Mutex::new(std::fs::read(state.join("tag-ids.json")).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()),
            state: state.to_path_buf(),
            declared: declaration,
            client,
            renamer: OnceLock::new(),
            built: Mutex::new(None),
            reading: AtomicBool::new(false),
            waited: AtomicBool::new(false),
            landed: AtomicBool::new(false),
            read_again: AtomicBool::new(false),
            reads: tokio::sync::watch::Sender::new(0),
            during_read: Mutex::new(None),
            laid_out: Mutex::new(None),
            me: me.clone(),
            pending_file,
            pending: Mutex::new(pending),
            made: Mutex::new(HashMap::new()),
            making: tokio::sync::Mutex::new(()),
            tag_ids: Mutex::new(HashMap::new()),
            replacing: Mutex::new(HashMap::new()),
            outbox,
            online: AtomicBool::new(true),
            draining: tokio::sync::Mutex::new(()),
            layout_cache: state.join("layout-cache.json"),
            not_uploaded: Mutex::new(crate::status::data_directory().join("not-uploaded")),
            prom: Mutex::new(()),
            hunt: Mutex::new(None),
        });
        inner.restore_layout();
        Ok(Drive { inner })
    }

    /// Lay out `library` as if it had just been read (tests).
    #[cfg(test)]
    fn hold(&self, library: Library) {
        let layout = build(&self.inner.declaration(), &library);
        *self.inner.built.lock().expect("layout lock") = Some(Held { built: Arc::new(Built { library, layout }), read_at: Some(Instant::now()) });
    }

    /// Read the library now and wait for it, however long it takes (a visit waits [`LISTING_WAIT`] at most). Whether
    /// the layout held is fresh afterwards: false when the read failed.
    pub async fn read_now(&self) -> bool {
        self.inner.out_of_date();
        loop {
            let mut ended = self.inner.reads.subscribe();
            let seen = *ended.borrow_and_update();
            let started = self.inner.start_read();
            if !started && !self.inner.reading.load(Ordering::SeqCst) {
                return false; // no runtime to read in
            }
            let _ = ended.wait_for(|count| *count != seen).await;
            // A read that was running already may have begun before this call: then another is read.
            if started {
                return self.inner.fresh().is_some();
            }
        }
    }

    /// Send what waits in the outbox; stops at the first file the server cannot be reached for.
    pub async fn drain(&self) -> usize {
        self.inner.drain().await
    }
}

/// A change that takes the picture out of the album.
fn without_member(album_id: &str, asset_id: &str) -> impl Fn(&mut Library) + Send + Sync + 'static {
    let (album_id, asset_id) = (album_id.to_owned(), asset_id.to_owned());
    move |library| library.albums.iter_mut().filter(|album| album.id == album_id).for_each(|album| album.asset_ids.retain(|id| *id != asset_id))
}

/// A change that puts the picture into the album, once.
fn with_member(album_id: &str, asset_id: &str) -> impl Fn(&mut Library) + Send + Sync + 'static {
    let (album_id, asset_id) = (album_id.to_owned(), asset_id.to_owned());
    move |library| {
        for album in library.albums.iter_mut().filter(|album| album.id == album_id) {
            if !album.asset_ids.contains(&asset_id) {
                album.asset_ids.push(asset_id.clone());
            }
        }
    }
}

/// Whether a file of this name is one desktops leave beside pictures: thrown away, never uploaded.
/// One call to the Gallery that changes a stack.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StackCall {
    /// Delete the stack; its members stay, unstacked.
    Delete(String),
    /// Make this member the stack's lead.
    Lead(String, String),
    /// Take this member, not the lead, out of the stack.
    Remove(String, String),
}

/// The calls that take `asset_id` out of `stack`: a stack left with one member is deleted, and a lead leaving hands
/// the lead to the next member first (the Gallery refuses to remove a stack's lead).
fn leaving(stack: &StackInfo, asset_id: &str) -> Vec<StackCall> {
    let rest: Vec<&String> = stack.members.iter().filter(|id| *id != asset_id).collect();
    if rest.len() < 2 {
        return vec![StackCall::Delete(stack.id.clone())];
    }
    let mut calls = Vec::new();
    if stack.lead == asset_id {
        calls.push(StackCall::Lead(stack.id.clone(), rest[0].clone()));
    }
    calls.push(StackCall::Remove(stack.id.clone(), asset_id.to_owned()));
    calls
}

/// The members of `stack` with `asset_id` joined: the lead first, the others in their order, the new one last (it
/// takes the next number).
fn joined(stack: &StackInfo, asset_id: &str) -> Vec<String> {
    let mut members = vec![stack.lead.clone()];
    members.extend(stack.members.iter().filter(|id| **id != stack.lead && *id != asset_id).cloned());
    members.push(asset_id.to_owned());
    members
}

/// The lead's new file name when its stack folder is renamed to `name`: the lead's number and extension stay.
fn renamed_lead(lead_name: &str, name: &str) -> Option<String> {
    if name.is_empty() || name.contains('/') || name.trim() != name || name.starts_with('.') {
        return None;
    }
    let (stem, extension) = match lead_name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
        _ => (lead_name, None),
    };
    let number = if stack_folder_name(lead_name) != stem { "_1" } else { "" };
    Some(match extension {
        Some(extension) => format!("{name}{number}.{extension}"),
        None => format!("{name}{number}"),
    })
}

/// The library with `asset_id` out of its stack, as [`leaving`] leaves it.
fn without_stack_member(stack_id: &str, asset_id: &str) -> impl Fn(&mut Library) + Send + Sync + 'static {
    let (stack_id, asset_id) = (stack_id.to_owned(), asset_id.to_owned());
    move |library: &mut Library| {
        let names: HashMap<String, String> = library.pictures.iter().map(|(id, picture)| (id.clone(), picture.asset.original_file_name.clone())).collect();
        for stack in library.stacks.iter_mut().filter(|stack| stack.id == stack_id) {
            stack.members.retain(|id| *id != asset_id);
            if stack.lead == asset_id {
                if let Some(next) = stack.members.first() {
                    stack.lead = next.clone();
                    stack.lead_name = names.get(next).cloned().unwrap_or_default();
                }
            }
        }
        library.stacks.retain(|stack| stack.members.len() >= 2);
    }
}

/// The library with the stack `old` replaced by `stack` (a join makes the stack anew, under a new id).
fn with_stack(old: &str, stack: StackInfo) -> impl Fn(&mut Library) + Send + Sync + 'static {
    let old = old.to_owned();
    move |library: &mut Library| {
        library.stacks.retain(|existing| existing.id != old && existing.id != stack.id);
        for existing in &mut library.stacks {
            existing.members.retain(|id| !stack.members.contains(id));
        }
        library.stacks.retain(|existing| existing.members.len() >= 2);
        library.stacks.push(stack.clone());
    }
}

pub fn is_junk(name: &str) -> bool {
    name.starts_with("._") || ["desktop.ini", ".ds_store", "thumbs.db"].contains(&name.to_lowercase().as_str())
}

impl Inner {
    fn declaration(&self) -> Arc<Declaration> {
        self.effective.lock().expect("declaration lock").clone()
    }

    /// Follow the declared tags by id: one Immich now calls by another value is that value in the tree; one seen for
    /// the first time is remembered by its id (kept in `tag-ids.json`).
    fn follow(&self, tags: &[(String, String)]) {
        let by_id: HashMap<&str, &str> = tags.iter().map(|(id, value)| (id.as_str(), value.as_str())).collect();
        let by_value: HashMap<&str, &str> = tags.iter().map(|(id, value)| (value.as_str(), id.as_str())).collect();
        let mut known = self.known.lock().expect("known tags lock");
        let before = known.clone();
        let mut effective = self.declared.clone();
        for declared in self.declared.tags() {
            match known.get(&declared).and_then(|id| by_id.get(id.as_str())) {
                Some(current) if *current != declared => effective = effective.renamed(&declared, current),
                Some(_) => {}
                None => {
                    if let Some(id) = by_value.get(declared.as_str()) {
                        known.insert(declared.clone(), (*id).to_owned());
                    }
                }
            }
        }
        if *known != before {
            if let Err(error) = write_durably(&self.state.join("tag-ids.json"), &serde_json::to_vec_pretty(&*known).expect("tag ids serialise")) {
                log::warn!("could not keep the ids of the declared tags: {error}");
            }
        }
        *self.effective.lock().expect("declaration lock") = Arc::new(effective);
    }

    /// Load the library kept on disk by an earlier run, laid out by the declaration of this one (a cache written under
    /// another declaration is as good: the layout is built from the library alone). A file that cannot be read is
    /// ignored; the next read of the library makes a new one.
    fn restore_layout(&self) {
        let bytes = match std::fs::read(&self.layout_cache) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                log::info!("no library kept by an earlier run in {}: the declared folders answer, empty, until the first read", self.layout_cache.display());
                return;
            }
            Err(error) => {
                log::warn!("the library kept by an earlier run cannot be read ({}): {error}", self.layout_cache.display());
                return;
            }
        };
        let library = match serde_json::from_slice::<Library>(&bytes) {
            Ok(library) => library,
            Err(error) => {
                log::warn!("the library kept by an earlier run is not usable ({}): {error}", self.layout_cache.display());
                return;
            }
        };
        log::info!("the library kept by an earlier run answers until the first read: {} pictures, {} albums", library.pictures.len(), library.albums.len());
        self.follow(&library.tags);
        let layout = build(&self.declaration(), &library);
        *self.built.lock().expect("layout lock") = Some(Held { built: Arc::new(Built { library, layout }), read_at: None });
    }

    /// Keep the library just read on disk, for a restart while the server cannot be reached.
    fn keep_layout(&self, library: &Library) {
        let bytes = serde_json::to_vec(library).expect("the library serialises");
        if let Err(error) = write_durably(&self.layout_cache, &bytes) {
            log::warn!("could not keep the library for offline use in {}: {error}", self.layout_cache.display());
        }
    }

    /// Write the drive's state to `cimx.prom` in the state folder. It never fails an operation: a file that cannot be
    /// written is logged.
    fn write_prom(&self) {
        let _writing = self.prom.lock().expect("prom lock");
        let status = crate::status::Status {
            online: Some(self.online.load(Ordering::SeqCst)),
            describe_units_used: None,
            hunt: self.hunt.lock().expect("hunt lock").clone(),
            ..crate::status::local(&self.state, &self.not_uploaded.lock().expect("folder lock"), None, None)
        };
        if let Err(error) = crate::status::write_prometheus(&self.state, &status) {
            log::warn!("could not write {} in {}: {error}", crate::status::PROMETHEUS_FILE, self.state.display());
        }
    }

    /// Note whether the server can be reached; a change is written to `cimx.prom`.
    fn set_online(&self, online: bool) {
        if self.online.swap(online, Ordering::SeqCst) != online {
            self.write_prom();
        }
    }

    /// Refuse at once what only the server can do while it cannot be reached; `what` names it.
    fn needs_server(&self, what: &str) -> Result<(), StoreError> {
        match self.online.load(Ordering::SeqCst) {
            true => Ok(()),
            false => Err(StoreError::Source(SourceError::Offline(format!("{what} needs the server")))),
        }
    }

    fn fresh(&self) -> Option<Arc<Built>> {
        let held = self.built.lock().expect("layout lock");
        held.as_ref().filter(|held| held.read_at.is_some_and(|at| at.elapsed() < FRESHNESS)).map(|held| held.built.clone())
    }

    /// The layout held, however old.
    fn held(&self) -> Option<Arc<Built>> {
        self.built.lock().expect("layout lock").as_ref().map(|held| held.built.clone())
    }

    /// The layout to answer from. A fresh one at once; else a read is started in the background and the layout held
    /// answers at once, however old (after a restart, the library the last run kept). Only with nothing held at all,
    /// the very first start, does one visit wait, once, up to [`LISTING_WAIT`]; past that, and for every other visit,
    /// the declared folders answer, empty. A slow server makes the tree old, never an error, and never slow.
    async fn layout(&self) -> Arc<Built> {
        if let Some(built) = self.fresh() {
            return built;
        }
        let mut ended = self.reads.subscribe();
        let seen = *ended.borrow_and_update();
        self.start_read();
        if let Some(built) = self.held() {
            return built;
        }
        if !self.waited.swap(true, Ordering::SeqCst) {
            let _ = tokio::time::timeout(LISTING_WAIT, ended.wait_for(|count| *count != seen)).await;
            if let Some(built) = self.held() {
                return built;
            }
            log::info!("the library is still being read; the declared folders answer, empty, until it is");
        }
        Arc::new(Built { layout: build(&self.declaration(), &Library::default()), library: Library::default() })
    }

    /// Start a read of the library in the background, unless one runs. Whether this call started it.
    fn start_read(&self) -> bool {
        if self.reading.swap(true, Ordering::SeqCst) {
            return false;
        }
        let (Some(inner), Ok(runtime)) = (self.me.upgrade(), tokio::runtime::Handle::try_current()) else {
            self.reading.store(false, Ordering::SeqCst);
            return false;
        };
        self.read_again.store(false, Ordering::SeqCst);
        *self.during_read.lock().expect("changes lock") = Some(Vec::new());
        runtime.spawn(async move { inner.read().await });
        true
    }

    /// Read the library and lay it out; a read that fails leaves the layout held, and says why.
    async fn read(&self) {
        let started = Instant::now();
        match read_library(&self.client, self.declared.media, false).await {
            Ok(library) => {
                let (pictures, albums) = (library.pictures.len(), library.albums.len());
                // Laying out and writing the library down durably is blocking work: off the runtime's workers, so the
                // visits waiting meanwhile are answered on time.
                match self.me.upgrade() {
                    Some(inner) => {
                        if let Err(error) = tokio::task::spawn_blocking(move || inner.install(library)).await {
                            log::warn!("laying out the library read failed: {error}");
                        }
                    }
                    None => self.install(library),
                }
                let took = started.elapsed();
                let report = format!("the library was read in {} ms: {pictures} pictures, {albums} albums", took.as_millis());
                if took >= SLOW_READ || !self.landed.swap(true, Ordering::SeqCst) {
                    log::info!("{report}");
                } else {
                    log::debug!("{report}");
                }
            }
            Err(error) => {
                *self.during_read.lock().expect("changes lock") = None;
                let answering = match self.held() {
                    Some(_) => "the layout read earlier answers",
                    None => "the declared folders answer, empty",
                };
                log::warn!("reading the library failed after {} ms: {error}; {answering}", started.elapsed().as_millis());
            }
        }
        self.reading.store(false, Ordering::SeqCst);
        self.reads.send_modify(|count| *count += 1);
    }

    /// Lay out a library just read, with the changes made while it was read, and tell the mount.
    fn install(&self, mut library: Library) {
        // The server answered: whatever marked it unreachable (a failed upload) is over.
        self.set_online(true);
        self.follow(&library.tags);
        self.keep_layout(&library);
        {
            let mut held = self.built.lock().expect("layout lock");
            let changes = self.during_read.lock().expect("changes lock").take().unwrap_or_default();
            for change in &changes {
                change(&mut library);
            }
            let layout = build(&self.declaration(), &library);
            *self.hunt.lock().expect("hunt lock") = Some(crate::status::hunt_counts(&layout.findings));
            let read_at = (!self.read_again.swap(false, Ordering::SeqCst)).then(Instant::now);
            *held = Some(Held { built: Arc::new(Built { library, layout }), read_at });
        }
        self.write_prom();
        let laid_out = self.laid_out.lock().expect("notice lock").clone();
        if let Some(laid_out) = laid_out {
            laid_out();
        }
    }

    /// What was read is out of date: the next visit reads again (a read running now brings what is out of date too).
    fn out_of_date(&self) {
        if let Some(held) = self.built.lock().expect("layout lock").as_mut() {
            held.read_at = None;
        }
        if self.reading.load(Ordering::SeqCst) {
            self.read_again.store(true, Ordering::SeqCst);
        }
    }

    /// Change the held library in place, without reading it again; a read running now gets the change too.
    fn change(&self, change: Change) {
        let mut held = self.built.lock().expect("layout lock");
        if let Some(current) = held.as_mut() {
            let mut library = current.built.library.clone();
            change(&mut library);
            let layout = build(&self.declaration(), &library);
            current.built = Arc::new(Built { library, layout });
        }
        if let Some(during) = self.during_read.lock().expect("changes lock").as_mut() {
            during.push(change);
        }
    }

    async fn list(&self, path: &[String]) -> Result<ExtensionListing, SourceError> {
        if path.is_empty() {
            let root = build(&self.declaration(), &Library::default());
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
        let built = self.layout().await;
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
        let declaration = self.declaration();
        let place = place_of(&declaration, path).ok_or(StoreError::NotHere)?;
        if place.target != Target::Folder || place.stack.is_some() || name.starts_with('.') || name.trim() != name || name.is_empty() {
            return Err(StoreError::NotHere);
        }
        let lowered = crate::case::lower(name);
        let name = lowered.as_str();
        let wanted = clash_key(name);
        let mut taken: Vec<String> = Vec::new();
        match self.fresh() {
            Some(built) => taken.extend(built.layout.listings.get(path).into_iter().flat_map(|listing| listing.folders.iter().map(|folder| folder.name.clone()))),
            None => taken.extend(build(&declaration, &Library::default()).listings.get(path).into_iter().flat_map(|listing| listing.folders.iter().map(|folder| folder.name.clone()))),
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
        write_durably(&self.pending_file, &serde_json::to_vec_pretty(pending).expect("pending albums serialise"))?;
        self.write_prom();
        Ok(())
    }

    /// Upload and place a file; with `queue`, a file the server cannot be reached for waits in the outbox.
    async fn store(&self, path: &[String], file: &Path, name: &str, modified: DateTime<Utc>, queue: bool) -> Result<Stored, StoreError> {
        let declaration = self.declaration();
        let place = place_of(&declaration, path).ok_or(StoreError::NotHere)?;
        // A file saved over a picture shown under this name in this folder is a new version of it. The mount names the
        // picture it saw under that name; else the layout held now (never read again for this) is asked.
        let hinted = self.replacing.lock().expect("replacing lock").remove(&(path.to_vec(), name.to_owned()));
        let earlier = hinted.or_else(|| self.named(path, name));
        // A new version keeps the old picture's own file name (the shown one may carry a clash marker).
        let mut upload_name = name.to_owned();
        if let Some(old) = &earlier {
            if let Ok(asset) = self.client.asset(old).await {
                upload_name = asset.original_file_name;
            }
        }
        // A new picture gets its name in lower case; a new version keeps the name the picture has.
        if earlier.is_none() {
            upload_name = crate::case::lower(&upload_name);
        }
        let name = upload_name.as_str();
        let uploaded = match self.uploader.upload(file, name, modified).await {
            Ok(uploaded) => uploaded,
            Err(UploadError::Source(SourceError::Offline(reason))) => {
                self.set_online(false);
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
        if earlier.as_deref() == Some(uploaded.asset_id()) {
            return Ok(Stored::Placed); // the same bytes saved again: nothing changed
        }
        // Only a new picture is a new version; bytes the library holds already are a duplicate as anywhere else.
        let earlier = earlier.filter(|_| matches!(uploaded, Uploaded::Created(_)));
        if earlier.is_none() && !takes(place.folder.duplicates, &uploaded) {
            return Err(StoreError::Duplicate);
        }
        self.place(path, &place, uploaded.asset_id()).await.map_err(|error| StoreError::Source(source_error(error)))?;
        if let Some(old) = earlier {
            crate::rename::carry_to_new_version(&self.client, &old, uploaded.asset_id()).await.map_err(|error| StoreError::Refused(format!("the new version is in; carrying the old one's items failed: {error}")))?;
            // The old picture is in the trash; what else the carrying changed shows after the next read.
            self.change(Arc::new(move |library: &mut Library| {
                library.pictures.remove(&old);
                library.albums.iter_mut().for_each(|album| album.asset_ids.retain(|id| *id != old));
            }));
            self.out_of_date();
        }
        Ok(Stored::Placed)
    }

    /// The picture listed in the folder under this file name in the layout held now, if one is.
    fn named(&self, path: &[String], name: &str) -> Option<String> {
        let built = self.held()?;
        let listing = built.layout.listings.get(path)?;
        listing.assets.iter().find(|id| built.library.pictures.get(*id).is_some_and(|picture| crate::case::same(&picture.asset.original_file_name, name))).cloned()
    }

    /// Give the picture the place's tags and album, and show it in the layout at once.
    async fn place(&self, path: &[String], place: &Place<'_>, asset_id: &str) -> Result<(), immich_api::ApiError> {
        let ids = self.tag_ids(&place.tags).await?;
        crate::gallery::wait_for_metadata(&self.client, METADATA_WAIT).await;
        self.client.tag_assets_with(&ids, &[asset_id.to_owned()]).await?;
        let album = match &place.target {
            Target::Folder => None,
            Target::Album(album_id) => {
                self.client.add_assets_to_album(album_id, &[asset_id.to_owned()]).await?;
                Some((album_id.clone(), None))
            }
            Target::Pending(name) => Some(self.join_pending(&path[..path.len() - 1], name, asset_id).await?),
        };
        let found = self.client.asset(asset_id).await?;
        let camera = crate::gallery::camera_of(&found);
        self.show(to_asset(found), camera, &place.tags, album);
        if let Some(stack_id) = &place.stack {
            self.join_stack(stack_id, asset_id).await?;
        }
        Ok(())
    }

    /// The stack of this id in the layout held, if any.
    async fn stack(&self, stack_id: &str) -> Option<StackInfo> {
        self.layout().await.library.stacks.iter().find(|stack| stack.id == stack_id).cloned()
    }

    /// Put the picture into the stack as its last member. The Gallery adds to no stack, so the stack is made anew with
    /// the lead first, as [`crate::rename`] does; a picture in another stack leaves that one first.
    async fn join_stack(&self, stack_id: &str, asset_id: &str) -> Result<(), immich_api::ApiError> {
        let stack = self.stack(stack_id).await.ok_or_else(|| immich_api::ApiError::Protocol(format!("the stack {stack_id} is not in the library read")))?;
        if stack.members.iter().any(|id| id == asset_id) {
            return Ok(());
        }
        let other = self.layout().await.library.stacks.iter().find(|other| other.members.iter().any(|id| id == asset_id)).cloned();
        if let Some(other) = other {
            self.leave_stack(&other, asset_id).await?;
        }
        let members = joined(&stack, asset_id);
        self.client.delete_stack(&stack.id).await?;
        let made = self.client.create_stack(&members).await.inspect_err(|error| log::warn!("the stack of {} was taken apart to add {asset_id}, and making it again failed: {error}", stack.lead_name))?;
        if made.primary_asset_id != stack.lead {
            self.client.set_stack_primary(&made.id, &stack.lead).await?;
        }
        self.update(with_stack(&stack.id, StackInfo { id: made.id, lead: stack.lead.clone(), lead_name: stack.lead_name.clone(), members }));
        Ok(())
    }

    /// Take the picture out of the stack, as [`leaving`] says.
    async fn leave_stack(&self, stack: &StackInfo, asset_id: &str) -> Result<(), immich_api::ApiError> {
        for call in leaving(stack, asset_id) {
            match call {
                StackCall::Delete(id) => self.client.delete_stack(&id).await?,
                StackCall::Lead(id, lead) => {
                    self.client.set_stack_primary(&id, &lead).await?;
                }
                StackCall::Remove(id, member) => self.client.remove_from_stack(&id, &member).await?,
            }
        }
        self.update(without_stack_member(&stack.id, asset_id));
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
        let mut found: HashMap<String, String> = crate::case::ids_by_lower_value(self.client.tags().await?.into_iter().map(|tag| (tag.value, tag.id)));
        let missing: Vec<String> = tags.iter().filter(|tag| !found.contains_key(*tag)).cloned().collect();
        if !missing.is_empty() {
            found.extend(self.client.upsert_tags(&missing).await?.into_iter().map(|tag| (crate::case::lower(&tag.value), tag.id)));
        }
        let mut ids = self.tag_ids.lock().expect("tag lock");
        *ids = found;
        known(&ids).ok_or_else(|| immich_api::ApiError::Protocol("a tag Immich made is not in its list".into()))
    }

    /// Show a picture just placed, without reading the library again.
    fn show(&self, asset: Asset, camera: Option<String>, tags: &[String], album: Option<(String, Option<AlbumInfo>)>) {
        let tags = tags.to_vec();
        self.change(Arc::new(move |library: &mut Library| {
            let id = asset.id.clone();
            let picture = library.pictures.entry(id.clone()).or_insert_with(|| Picture { asset: asset.clone(), camera: camera.clone(), tags: BTreeSet::new() });
            picture.tags.extend(tags.iter().cloned());
            if let Some((album_id, made)) = &album {
                if let Some(made) = made.as_ref().filter(|made| !library.albums.iter().any(|album| album.id == made.id)) {
                    library.albums.push(made.clone());
                }
                if let Some(album) = library.albums.iter_mut().find(|album| album.id == *album_id) {
                    if !album.asset_ids.contains(&id) {
                        album.asset_ids.push(id);
                    }
                }
            }
        }));
    }

    /// Change the laid-out library in place, without reading it again.
    fn update(&self, change: impl Fn(&mut Library) + Send + Sync + 'static) {
        self.change(Arc::new(change));
    }

    /// Carry out a plan: tags on, tags off, then the trash (pictures keep their tags there). The layout follows.
    async fn carry_out(&self, plan: &Plan) -> Result<(), StoreError> {
        let fail = |error: immich_api::ApiError| StoreError::Source(source_error(error));
        if !plan.tag.is_empty() || !plan.untag.is_empty() {
            crate::gallery::wait_for_metadata(&self.client, METADATA_WAIT).await;
        }
        for (tag, ids) in &plan.tag {
            let tag_ids = self.tag_ids(std::slice::from_ref(tag)).await.map_err(fail)?;
            self.client.tag_assets_with(&tag_ids, &ids.iter().cloned().collect::<Vec<_>>()).await.map_err(fail)?;
        }
        // The Gallery writes each changed picture's sidecar and reads it back: a second change to the same picture before
        // that ran can be undone by it, so a move (tag on, tag off) waits between its two halves.
        if !plan.tag.is_empty() && !plan.untag.is_empty() {
            crate::gallery::wait_for_metadata(&self.client, METADATA_WAIT).await;
        }
        for (tag, ids) in &plan.untag {
            let tag_ids = self.tag_ids(std::slice::from_ref(tag)).await.map_err(fail)?;
            self.client.untag_assets(&tag_ids[0], &ids.iter().cloned().collect::<Vec<_>>()).await.map_err(fail)?;
        }
        if !plan.trash.is_empty() {
            self.client.delete_assets(&plan.trash.iter().cloned().collect::<Vec<_>>(), false).await.map_err(fail)?;
        }
        let plan = plan.clone();
        self.update(move |library| *library = plan.applied(library));
        Ok(())
    }

    /// Delete a picture from a folder: to the trash, or, where the top folder deletes by tag, its tag (in an album
    /// folder: its membership) comes off; one that would then show nowhere goes to the trash with its tags.
    async fn remove(&self, path: &[String], asset_id: &str) -> Result<(), StoreError> {
        self.needs_server("deleting a picture")?;
        let declaration = self.declaration();
        let place = place_of(&declaration, path).ok_or(StoreError::NotHere)?;
        let built = self.layout().await;
        let trash = || Plan { trash: [asset_id.to_owned()].into_iter().collect(), ..Plan::default() };
        let plan = match (place.folder.delete, &place.target) {
            (DeleteMode::Picture, _) => trash(),
            (DeleteMode::Tag, Target::Album(album_id)) => {
                self.client.remove_assets_from_album(album_id, &[asset_id.to_owned()]).await.map_err(|error| StoreError::Source(source_error(error)))?;
                self.update(without_member(album_id, asset_id));
                return Ok(());
            }
            (DeleteMode::Tag, _) => tag_removal(&declaration, &built.library, path, asset_id).ok_or(StoreError::NotHere)?,
        };
        self.carry_out(&plan).await
    }

    /// Take a folder away: an album is deleted (its pictures stay, with their tags), an empty album made here is
    /// forgotten, a tag folder's pictures lose its tags (or go to the trash where they would show nowhere else). The
    /// top folders come from the declaration and stay.
    async fn remove_folder(&self, path: &[String]) -> Result<(), StoreError> {
        let declaration = self.declaration();
        let last = path.last().ok_or(StoreError::NotHere)?;
        if let Some(name) = last.strip_prefix("p:") {
            let mut pending = self.pending.lock().expect("pending lock");
            pending.retain(|album| !(album.parent == path[..path.len() - 1] && album.name == name));
            return self.keep_pending(&pending).map_err(|error| StoreError::LocalFile(error.to_string()));
        }
        if let Some(stack_id) = last.strip_prefix("s:") {
            // Its members deleted one by one (`rm -r`), the folder is gone already: nothing is left to do.
            if !self.layout().await.layout.listings.contains_key(path) {
                return Ok(());
            }
            self.needs_server("removing a folder")?;
            // As an album folder: the stack goes, its pictures stay and show where their tags put them.
            self.client.delete_stack(stack_id).await.map_err(|error| StoreError::Source(source_error(error)))?;
            let stack_id = stack_id.to_owned();
            self.update(move |library| library.stacks.retain(|stack| stack.id != stack_id));
            return Ok(());
        }
        self.needs_server("removing a folder")?;
        if let Some(album_id) = last.strip_prefix("a:") {
            self.client.delete_album(album_id).await.map_err(|error| StoreError::Source(source_error(error)))?;
            let album_id = album_id.to_owned();
            self.update(move |library| library.albums.retain(|album| album.id != album_id));
            return Ok(());
        }
        let built = self.layout().await;
        let plan = folder_removal(&declaration, &built.library, path).ok_or(StoreError::NotHere)?;
        log::info!("{}: {} tag change(s), {} picture(s) to the trash", shown_path(&declaration, path), plan.untag.values().map(BTreeSet::len).sum::<usize>(), plan.trash.len());
        self.carry_out(&plan).await
    }

    /// Move a picture: the tags of the old folder's path that the new one lacks come off, the new one's go on; an
    /// album folder's membership goes with it.
    /// A new file name for a picture: asked of the helper next to the Gallery, which answers the preflight at once and
    /// renames after it (the tree shows the new name once the library is read again). Refused with the helper's reason,
    /// and refused while no helper is set or it cannot be reached, so nothing is left half done.
    async fn rename_file(&self, asset_id: &str, name: &str) -> Result<(), StoreError> {
        self.needs_server("renaming a picture")?;
        let lowered = crate::case::lower(name);
        let name = lowered.as_str();
        let Some(address) = self.renamer.get() else {
            return Err(StoreError::Refused("renaming a picture needs the cimx helper (setting layout.renamer)".to_owned()));
        };
        let url = format!("{}/rename", address.trim_end_matches('/'));
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(60)).build().map_err(|error| StoreError::Refused(error.to_string()))?;
        let answer = http
            .post(&url)
            .json(&serde_json::json!({"id": asset_id, "name": name}))
            .send()
            .await
            .map_err(|error| StoreError::Refused(format!("the helper cannot be reached: {error}")))?;
        let status = answer.status();
        let body: serde_json::Value = answer.json().await.unwrap_or_default();
        if status.as_u16() == 202 {
            log::info!("renaming {asset_id} to {name}");
            return Ok(());
        }
        let reason = body["refused"].as_str().unwrap_or("no reason given").to_owned();
        log::warn!("renaming {asset_id} to {name} refused: {reason}");
        Err(StoreError::Refused(reason))
    }

    async fn move_file(&self, from: &[String], asset_id: &str, to: &[String]) -> Result<(), StoreError> {
        self.needs_server("moving a picture")?;
        let declaration = self.declaration();
        let (source, target) = (place_of(&declaration, from).ok_or(StoreError::NotHere)?, place_of(&declaration, to).ok_or(StoreError::NotHere)?);
        let built = self.layout().await;
        let picture: BTreeSet<String> = [asset_id.to_owned()].into_iter().collect();
        let plan = tag_swap(&declaration, &built.library, from, to, &picture).ok_or(StoreError::NotHere)?;
        let fail = |error: immich_api::ApiError| StoreError::Source(source_error(error));
        // Out of a stack folder into anything but the same stack: the picture leaves the stack.
        if let Some(stack_id) = source.stack.as_ref().filter(|stack_id| target.stack.as_ref() != Some(*stack_id)) {
            if let Some(stack) = built.library.stacks.iter().find(|stack| stack.id == *stack_id) {
                self.leave_stack(stack, asset_id).await.map_err(fail)?;
            }
        }
        if let Target::Album(album_id) = &source.target {
            if target.target != source.target {
                self.client.remove_assets_from_album(album_id, &[asset_id.to_owned()]).await.map_err(fail)?;
                self.update(without_member(album_id, asset_id));
            }
        }
        self.carry_out(&plan).await?;
        match &target.target {
            Target::Album(album_id) if source.target != target.target => {
                self.client.add_assets_to_album(album_id, &[asset_id.to_owned()]).await.map_err(fail)?;
                self.update(with_member(album_id, asset_id));
            }
            Target::Pending(name) => {
                let (album_id, made) = self.join_pending(&to[..to.len() - 1], name, asset_id).await.map_err(fail)?;
                self.update(move |library| {
                    if let Some(made) = made.as_ref().filter(|made| !library.albums.iter().any(|album| album.id == made.id)) {
                        library.albums.push(made.clone());
                    }
                });
                self.update(with_member(&album_id, asset_id));
            }
            _ => {}
        }
        if let Some(stack_id) = target.stack.as_ref().filter(|stack_id| source.stack.as_ref() != Some(*stack_id)) {
            self.join_stack(stack_id, asset_id).await.map_err(fail)?;
        }
        Ok(())
    }

    /// Move or rename a folder. In place, a tag folder renames its tag in Immich (every top folder follows) and an
    /// album or an empty album made here is renamed. Elsewhere, a tag folder keeps its name and its pictures change
    /// that tag, and an album's pictures change the tags of its place. Anything else is refused, never answered with
    /// EXDEV: a program would then copy and delete file by file, and a delete of a picture is a delete.
    async fn move_folder(&self, from: &[String], parent: &[String], name: &str) -> Result<(), StoreError> {
        let declaration = self.declaration();
        let (last, from_parent) = from.split_last().ok_or(StoreError::NotHere)?;
        let lowered = crate::case::lower(name);
        let name = lowered.as_str();
        let in_place = from_parent == parent;
        let fail = |error: immich_api::ApiError| StoreError::Source(source_error(error));
        if let Some(old) = last.strip_prefix("p:") {
            if in_place && old == name {
                return Ok(());
            }
            let target = place_of(&declaration, parent).ok_or(StoreError::NotHere)?;
            if target.target != Target::Folder || self.name_taken(parent, name) {
                return Err(if target.target != Target::Folder { StoreError::NotHere } else { StoreError::Exists });
            }
            let mut pending = self.pending.lock().expect("pending lock");
            for album in pending.iter_mut().filter(|album| album.parent == from_parent && album.name == old) {
                album.parent = parent.to_vec();
                album.name = name.to_owned();
            }
            return self.keep_pending(&pending).map_err(|error| StoreError::LocalFile(error.to_string()));
        }
        self.needs_server("moving or renaming a folder")?;
        let built = self.layout().await;
        if let Some(stack_id) = last.strip_prefix("s:") {
            // In place only: the lead takes the name, by the rename of a picture (the helper's, where it is allowed).
            let stack = built.library.stacks.iter().find(|stack| stack.id == stack_id).ok_or(StoreError::NotHere)?;
            if !in_place || !built.library.pictures.contains_key(&stack.lead) {
                return Err(StoreError::NotHere);
            }
            if clash_key(&stack_folder_name(&stack.lead_name)) == clash_key(name) {
                return Ok(());
            }
            let lead_name = renamed_lead(&stack.lead_name, name).ok_or(StoreError::NotHere)?;
            return self.rename_file(&stack.lead, &lead_name).await;
        }
        if let Some(album_id) = last.strip_prefix("a:") {
            let album = built.library.albums.iter().find(|album| album.id == album_id).ok_or(StoreError::NotHere)?;
            if !in_place {
                let target = place_of(&declaration, parent).ok_or(StoreError::NotHere)?;
                if target.target != Target::Folder {
                    return Err(StoreError::NotHere);
                }
                let pictures: BTreeSet<String> = album.asset_ids.iter().cloned().collect();
                let plan = tag_swap(&declaration, &built.library, from_parent, parent, &pictures).ok_or(StoreError::NotHere)?;
                self.carry_out(&plan).await?;
            }
            if name != album.name {
                if self.name_taken(parent, name) {
                    return Err(StoreError::Exists);
                }
                self.client.update_album(album_id, &AlbumChanges { name: Some(name.to_owned()), ..AlbumChanges::default() }).await.map_err(fail)?;
                let (album_id, name) = (album_id.to_owned(), name.to_owned());
                self.update(move |library| library.albums.iter_mut().filter(|album| album.id == album_id).for_each(|album| album.name = name.clone()));
            }
            return Ok(());
        }
        let value = last.strip_prefix("t:").ok_or(StoreError::NotHere)?;
        // The folder's own name: a value with a name of its own keeps it (the declaration says it; a tag renamed in
        // Immich would not change what the folder shows).
        let shown = declaration.shown_name(value);
        if in_place {
            return if shown == value { self.rename_tag(value, name).await } else if name == shown { Ok(()) } else { Err(StoreError::NotHere) };
        }
        if name != shown {
            return Err(StoreError::NotHere);
        }
        let target: Vec<String> = [parent, &[tag_key(value)][..]].concat();
        let pictures = pictures_under(&built.layout, from);
        let plan = tag_swap(&declaration, &built.library, from, &target, &pictures).ok_or(StoreError::NotHere)?;
        self.carry_out(&plan).await
    }

    /// Whether a folder in the folder at `path` has this name already (case ignored): a declared tag folder, an album,
    /// an empty album made here.
    fn name_taken(&self, path: &[String], name: &str) -> bool {
        let wanted = clash_key(name);
        let listed = self.fresh().and_then(|built| built.layout.listings.get(path).map(|listing| listing.folders.iter().map(|folder| folder.name.clone()).collect::<Vec<_>>()));
        let listed = listed.unwrap_or_else(|| {
            build(&self.declaration(), &Library::default()).listings.get(path).map(|listing| listing.folders.iter().map(|folder| folder.name.clone()).collect()).unwrap_or_default()
        });
        let pending = self.pending.lock().expect("pending lock");
        listed.iter().chain(pending.iter().filter(|album| album.parent == path).map(|album| &album.name)).any(|taken| clash_key(taken) == wanted)
    }

    /// Rename a declared tag in Immich. The drives follow it by its id; the declaration itself is changed by its
    /// keeper: the change it needs is logged and written to `declaration.proposed.toml` in this drive's state.
    async fn rename_tag(&self, value: &str, name: &str) -> Result<(), StoreError> {
        let lowered = crate::case::lower(name);
        let name = lowered.as_str();
        if name == value {
            return Ok(());
        }
        let declaration = self.declaration();
        if name.is_empty() || name.contains('/') || name.trim() != name || name.starts_with('.') {
            return Err(StoreError::NotHere);
        }
        if declaration.tags().iter().any(|tag| clash_key(tag) == clash_key(name)) {
            return Err(StoreError::Exists);
        }
        let tag_id = self.tag_ids(&[value.to_owned()]).await.map_err(|error| StoreError::Source(source_error(error)))?.remove(0);
        self.client.update_tag(&tag_id, &TagChanges { name: Some(name.to_owned()), ..TagChanges::default() }).await.map_err(|error| StoreError::Source(source_error(error)))?;
        self.tag_ids.lock().expect("tag lock").clear();
        let declared = self.known.lock().expect("known tags lock").iter().find(|(_, id)| **id == tag_id).map(|(declared, _)| declared.clone()).unwrap_or_else(|| value.to_owned());
        let proposed = self.declared.renamed(&declared, name);
        let file = self.state.join("declaration.proposed.toml");
        if let Err(error) = write_durably(&file, proposed.to_toml().as_bytes()) {
            log::warn!("could not write {}: {error}", file.display());
        }
        log::warn!("the tag {declared} is now {name} in Immich: the declaration should say so (written to {})", file.display());
        *self.effective.lock().expect("declaration lock") = Arc::new(declaration.renamed(value, name));
        let (value, name) = (value.to_owned(), name.to_owned());
        self.update(move |library| {
            for picture in library.pictures.values_mut() {
                if picture.tags.remove(&value) {
                    picture.tags.insert(name.clone());
                }
            }
        });
        Ok(())
    }

    /// Keep a file in the outbox: its bytes and what it is, both on disk before the writer is told it is saved.
    fn queue(&self, path: &[String], file: &Path, name: &str, modified: DateTime<Utc>) -> std::io::Result<()> {
        let stem = format!("{:020}", Utc::now().timestamp_nanos_opt().unwrap_or_default());
        let bytes = self.outbox.join(format!("{stem}.bytes"));
        std::fs::copy(file, &bytes)?;
        std::fs::File::open(&bytes)?.sync_all()?;
        let waiting = Waiting { path: path.to_vec(), name: name.to_owned(), modified };
        write_durably(&self.outbox.join(format!("{stem}.json")), &serde_json::to_vec(&waiting).expect("an outbox entry serialises"))?;
        self.write_prom();
        Ok(())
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
                    self.write_prom();
                }
                Err(StoreError::Source(SourceError::Offline(_) | SourceError::Busy)) => break,
                Err(error) => {
                    log::warn!("{} from the outbox was not taken: {error}; it is kept in {}", waiting.name, self.outbox.join("failed").display());
                    for file in [&entry, &bytes] {
                        if let Some(file_name) = file.file_name() {
                            let _ = std::fs::rename(file, self.outbox.join("failed").join(file_name));
                        }
                    }
                    self.write_prom();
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
pub fn write_durably(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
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
        self.inner.out_of_date();
    }

    fn when_laid_out(&self, laid_out: Arc<dyn Fn() + Send + Sync>) {
        *self.inner.laid_out.lock().expect("notice lock") = Some(laid_out);
    }

    fn takes_files(&self, path: &[String]) -> bool {
        place_of(&self.inner.declaration(), path).is_some()
    }

    fn replaces(&self, path: &[String]) -> bool {
        self.takes_files(path)
    }

    fn replacing(&self, path: &[String], name: &str, asset_id: &str) {
        self.inner.replacing.lock().expect("replacing lock").insert((path.to_vec(), name.to_owned()), asset_id.to_owned());
    }

    fn alias(&self, path: &[String], name: &str) -> Option<String> {
        // Only at the root: an operating system's own folder in the Pictures folder is a folder of the root.
        let declaration = self.inner.declaration();
        path.is_empty().then(|| crate::case::alias_of(&declaration.aliases(), name).map(str::to_owned)).flatten()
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

    fn remove<'a>(&'a self, path: &'a [String], asset_id: &'a str) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(self.inner.remove(path, asset_id))
    }

    fn remove_folder<'a>(&'a self, path: &'a [String]) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(self.inner.remove_folder(path))
    }

    fn move_file<'a>(&'a self, from: &'a [String], asset_id: &'a str, to: &'a [String]) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(self.inner.move_file(from, asset_id, to))
    }

    fn rename_file<'a>(&'a self, _path: &'a [String], asset_id: &'a str, name: &'a str) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(self.inner.rename_file(asset_id, name))
    }

    fn move_folder<'a>(&'a self, from: &'a [String], parent: &'a [String], name: &'a str) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(self.inner.move_folder(from, parent, name))
    }

    fn connection(&self, online: bool) {
        self.inner.online.store(online, Ordering::SeqCst);
        self.inner.write_prom();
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
        // Nothing answers on port 9: every request fails as offline at once.
        drive_at("http://127.0.0.1:9", state)
    }

    fn drive_at(server: &str, state: &Path) -> Drive {
        let declaration = Declaration::parse(include_str!("../tests/example.toml")).unwrap();
        // A request is tried once: a server that hangs up is not asked again.
        let client = Client::new(server, Some(immich_api::Credential::ApiKey("unused".into())), "cimx-tests")
            .unwrap()
            .with_retry_policy(immich_api::RetryPolicy { max_retries: 0, ..immich_api::RetryPolicy::default() });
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
        let picture = Picture { asset, camera: None, tags: ["photos".to_string()].into_iter().collect() };
        let album = AlbumInfo { id: "al".into(), name: name.into(), created_at: Utc::now(), foreign_owner: None, asset_ids: vec!["p1".into()] };
        Library { pictures: [("p1".to_string(), picture)].into_iter().collect(), albums: vec![album], tags: Vec::new(), stacks: Vec::new() }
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
        assert_eq!(drive.make_folder(&path(&["f:photos"]), "Party"), Ok("p:party".to_owned()));
        assert_eq!(drive.make_folder(&path(&["f:photos"]), "PARTY"), Err(StoreError::Exists), "a name made in upper case is the lower-case folder made already");
        assert_eq!(drive.make_folder(&path(&["f:photos"]), "party"), Err(StoreError::Exists), "names clash without case");
        assert_eq!(drive.make_folder(&path(&["f:photos"]), "TRIP"), Err(StoreError::Exists), "an album is there");
        assert_eq!(drive.make_folder(&path(&["f:screenshots"]), "Laptop"), Err(StoreError::Exists), "a declared tag folder is there");
        assert_eq!(drive.make_folder(&[], "new"), Err(StoreError::NotHere), "top folders come from the declaration");
        assert_eq!(drive.make_folder(&path(&["f:photos", "p:party"]), "inner"), Err(StoreError::NotHere), "no album in an album");
        assert_eq!(drive.make_folder(&path(&["f:photos"]), ".hidden"), Err(StoreError::NotHere));
        let listed = drive.list(&path(&["f:photos"])).await.unwrap();
        assert_eq!(listed.folders.iter().map(|folder| folder.name.as_str()).collect::<Vec<_>>(), ["family", "travel", "2025", "2026", "Trip", "party"]);
        assert!(drive.list(&path(&["f:photos", "p:party"])).await.unwrap().folders.is_empty());
        // Kept on this host across a restart.
        let again = self::drive(&state);
        again.hold(Library::default());
        assert!(again.list(&path(&["f:photos"])).await.unwrap().folders.iter().any(|folder| folder.key == "p:party"));
        again.connection(false);
        assert!(matches!(again.make_folder(&path(&["f:photos"]), "Later"), Err(StoreError::Source(SourceError::Offline(_)))));
    }

    #[test]
    fn a_tag_renamed_in_immich_is_followed_by_its_id_across_a_restart() {
        let state = state();
        let drive = drive(&state);
        drive.inner.follow(&[("id-laptop".into(), "laptop".into()), ("id-photos".into(), "photos".into())]);
        assert_eq!(drive.inner.declaration().kinds["device"].tags, ["laptop", "desktop"]);
        let again = self::drive(&state);
        again.inner.follow(&[("id-laptop".into(), "notebook".into()), ("id-photos".into(), "pictures".into())]);
        let followed = again.inner.declaration();
        assert_eq!(followed.kinds["device"].tags, ["notebook", "desktop"]);
        assert_eq!((followed.folders[1].name.as_str(), followed.folders[1].tag()), ("photos", "pictures"), "the folder keeps its name");
        assert!(again.takes_files(&path(&["f:screenshots", "t:notebook"])));
        assert!(!again.takes_files(&path(&["f:screenshots", "t:laptop"])));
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

    /// A server that keeps each request it is sent and hangs up without an answer: every call fails as offline, and
    /// what it kept shows what the drive asked for, in order.
    async fn hanging_up_server() -> (String, Arc<Mutex<Vec<String>>>) {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let kept = kept.clone();
                tokio::spawn(async move {
                    let mut received = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let count = stream.read(&mut chunk).await.unwrap_or(0);
                        if count == 0 {
                            break;
                        }
                        received.extend_from_slice(&chunk[..count]);
                        if let Some(end) = received.windows(4).position(|window| window == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&received[..end]).to_lowercase();
                            let length: usize = head.lines().find_map(|line| line.strip_prefix("content-length:")).and_then(|value| value.trim().parse().ok()).unwrap_or(0);
                            if received.len() >= end + 4 + length {
                                break;
                            }
                        }
                    }
                    kept.lock().unwrap().push(String::from_utf8_lossy(&received).into_owned());
                });
            }
        });
        (address, requests)
    }

    fn picture_ids(listing: &ExtensionListing) -> Vec<&str> {
        listing.assets.iter().map(|asset| asset.id.as_str()).collect()
    }

    /// A server that takes connections and never answers, as a Gallery far away reading a large library looks.
    async fn silent_server() -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let serving = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((connection, _)) = listener.accept().await {
                held.push(connection);
            }
        });
        (address, serving)
    }

    #[tokio::test]
    async fn a_slow_server_makes_the_tree_old_never_an_error() {
        let (server, serving) = silent_server().await;
        let state = state();
        let drive = drive_at(&server, &state);
        // Nothing held yet: one visit waits, once; every declared folder answers, empty; none is an error.
        let root = drive.list(&[]).await.unwrap();
        let started = Instant::now();
        for folder in &root.folders {
            let listing = drive.list(&path(&[&folder.key])).await.unwrap_or_else(|error| panic!("{} failed: {error}", folder.name));
            assert!(listing.assets.is_empty(), "{}", folder.name);
        }
        assert!(started.elapsed() < LISTING_WAIT + Duration::from_millis(500), "the visits waited {:?} together", started.elapsed());
        // A layout held, out of date: it answers at once while the read runs.
        drive.hold(library_with_album("Trip"));
        drive.forget();
        for _ in 0..2 {
            let started = Instant::now();
            assert_eq!(picture_ids(&drive.list(&path(&["f:photos", "a:al"])).await.unwrap()), ["p1"]);
            assert!(started.elapsed() < Duration::from_millis(500), "the held layout answers at once: {:?}", started.elapsed());
        }
        serving.abort();
    }

    #[tokio::test]
    async fn after_a_restart_the_kept_library_answers_at_once_while_a_slow_server_is_read() {
        let (server, serving) = silent_server().await;
        let state = state();
        drive(&state).inner.keep_layout(&library_with_album("Trip"));
        let restarted = drive_at(&server, &state);
        let started = Instant::now();
        let photos = restarted.list(&path(&["f:photos"])).await.unwrap();
        assert!(photos.folders.iter().any(|folder| folder.key == "a:al"), "the album folder is there: {:?}", photos.folders);
        assert_eq!(picture_ids(&restarted.list(&path(&["f:photos", "a:al"])).await.unwrap()), ["p1"]);
        assert!(started.elapsed() < Duration::from_millis(500), "no visit waits for the read: {:?}", started.elapsed());
        serving.abort();
    }

    #[tokio::test]
    async fn a_read_library_puts_the_hunt_counts_into_the_state_file() {
        let state = state();
        let drive = drive(&state);
        drive.hold(Library::default());
        let mut read = library_with_album("Trip");
        read.albums[0].asset_ids.clear();
        drive.inner.install(read);
        let text = std::fs::read_to_string(state.join("cimx.prom")).unwrap();
        assert!(text.contains("# TYPE cimx_hunt_findings gauge"), "{text}");
        assert!(text.lines().any(|line| line == "cimx_hunt_findings{fault=\"album-unplaced\"} 1"), "{text}");
    }

    #[tokio::test]
    async fn changes_made_while_a_read_runs_are_kept_for_what_it_brings() {
        let state = state();
        let drive = drive(&state);
        drive.hold(Library::default());
        *drive.inner.during_read.lock().unwrap() = Some(Vec::new());
        drive.inner.update(with_member("al", "p1"));
        // The read began before the picture joined the album.
        let mut read = library_with_album("Trip");
        read.albums[0].asset_ids.clear();
        drive.inner.install(read);
        let held = drive.inner.held().unwrap();
        assert_eq!(held.library.albums[0].asset_ids, ["p1"], "the change made during the read shows once");
        drive.inner.update(without_member("al", "p1"));
        assert!(drive.inner.held().unwrap().library.albums[0].asset_ids.is_empty());
        assert!(drive.inner.during_read.lock().unwrap().is_none(), "no read runs: nothing is kept");
    }

    #[tokio::test]
    async fn the_library_last_read_answers_after_a_restart_while_the_server_cannot_be_reached() {
        let state = state();
        let before = drive(&state);
        let library = library_with_album("Trip");
        // What a read of the library leaves behind (reading needs a server).
        before.inner.keep_layout(&library);
        assert!(state.join("layout-cache.json").is_file());
        // A new run, the server unreachable: the album is listed and lists its picture.
        let after = drive(&state);
        let photos = after.list(&path(&["f:photos"])).await.unwrap();
        assert!(photos.folders.iter().any(|folder| folder.key == "a:al" && folder.name == "Trip"));
        assert_eq!(picture_ids(&after.list(&path(&["f:photos", "a:al"])).await.unwrap()), ["p1"]);
        // Nothing was read, so nothing was written over the cache.
        assert_eq!(serde_json::from_slice::<Library>(&std::fs::read(state.join("layout-cache.json")).unwrap()).unwrap(), library);
    }

    #[tokio::test]
    async fn a_cache_that_cannot_be_read_is_ignored_and_the_declared_folders_answer_empty() {
        let state = state();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("layout-cache.json"), b"{ not the library").unwrap();
        let drive = drive(&state);
        let photos = drive.list(&path(&["f:photos"])).await.unwrap();
        assert!(photos.assets.is_empty());
        assert!(photos.folders.iter().any(|folder| folder.name == "family"), "the declared folders are there");
    }

    #[tokio::test]
    async fn the_outbox_is_sent_oldest_first_and_a_file_the_server_cannot_be_reached_for_stays() {
        let state = state();
        let (server, requests) = hanging_up_server().await;
        let drive = drive_at(&server, &state);
        let folder = path(&["f:screenshots", "t:laptop", "t:2026"]);
        // "b" is queued before "a": the order they were saved in, not their names, decides.
        let (older, newer) = (state.join("b.png"), state.join("a.png"));
        std::fs::write(&older, b"the file saved first").unwrap();
        std::fs::write(&newer, b"the file saved second").unwrap();
        drive.inner.queue(&folder, &older, "b.png", Utc::now()).unwrap();
        drive.inner.queue(&folder, &newer, "a.png", Utc::now()).unwrap();
        let waiting = |extension: &str| std::fs::read_dir(state.join("outbox")).unwrap().flatten().filter(|entry| entry.file_name().to_string_lossy().ends_with(extension)).count();
        assert_eq!((waiting(".json"), waiting(".bytes")), (2, 2));
        assert_eq!(drive.drain().await, 0, "the server hangs up: nothing is sent");
        assert_eq!((waiting(".json"), waiting(".bytes")), (2, 2), "both files stay where they were");
        assert!(std::fs::read_dir(state.join("outbox/failed")).unwrap().next().is_none(), "none was given up on");
        // The server heard of the oldest file only: the drain stopped at it.
        let heard = requests.lock().unwrap().clone();
        let (older_sum, newer_sum) = (immich_api::Sha1Checksum::of_file(&older).await.unwrap().to_base64(), immich_api::Sha1Checksum::of_file(&newer).await.unwrap().to_base64());
        assert!(!heard.is_empty());
        assert!(heard.iter().all(|request| request.contains(&older_sum) && !request.contains(&newer_sum)), "{heard:?}");
    }

    #[tokio::test]
    async fn what_needs_the_server_is_refused_at_once_while_it_cannot_be_reached() {
        let state = state();
        let drive = drive(&state);
        drive.hold(library_with_album("Trip"));
        assert_eq!(drive.make_folder(&path(&["f:photos"]), "Party"), Ok("p:party".to_owned()));
        drive.connection(false);
        let offline = |what: &str| Err(StoreError::Source(SourceError::Offline(format!("{what} needs the server"))));
        let photos = path(&["f:photos"]);
        let year = path(&["f:photos", "t:2026"]);
        assert_eq!(drive.remove(&photos, "p1").await, offline("deleting a picture"));
        assert_eq!(drive.move_file(&photos, "p1", &year).await, offline("moving a picture"));
        assert_eq!(drive.rename_file(&photos, "p1", "two.jpg").await, offline("renaming a picture"));
        assert_eq!(drive.remove_folder(&path(&["f:photos", "a:al"])).await, offline("removing a folder"));
        assert_eq!(drive.remove_folder(&year).await, offline("removing a folder"));
        assert_eq!(drive.move_folder(&path(&["f:photos", "a:al"]), &photos, "Journey").await, offline("moving or renaming a folder"));
        assert_eq!(drive.move_folder(&year, &photos, "2026").await, offline("moving or renaming a folder"));
        // Nothing changed: the album and its picture are still listed.
        assert!(drive.list(&photos).await.unwrap().folders.iter().any(|folder| folder.name == "Trip"));
        assert_eq!(picture_ids(&drive.list(&path(&["f:photos", "a:al"])).await.unwrap()), ["p1"]);
        // An empty album made here needs no server to be forgotten.
        assert_eq!(drive.remove_folder(&path(&["f:photos", "p:party"])).await, Ok(()));
        assert!(!drive.list(&photos).await.unwrap().folders.iter().any(|folder| folder.key == "p:party"));
        // Back online, the same calls are tried (and here fail, nothing answers).
        drive.connection(true);
        assert!(!matches!(drive.remove(&photos, "p1").await, Err(StoreError::Source(SourceError::Offline(reason))) if reason.ends_with("needs the server")));
    }

    #[tokio::test]
    async fn the_drive_writes_its_state_for_the_reporter_when_it_changes() {
        let state = state();
        let drive = drive(&state);
        // The files kept for the user are the machine's own: here, two in a folder of this test.
        let kept = state.join("kept");
        std::fs::create_dir_all(kept.join("Trip")).unwrap();
        std::fs::write(kept.join("Trip/a.jpg"), b"x").unwrap();
        std::fs::write(kept.join("b.jpg"), b"x").unwrap();
        *drive.inner.not_uploaded.lock().unwrap() = kept;
        let prom = || std::fs::read_to_string(state.join("cimx.prom")).unwrap_or_default();
        assert_eq!(prom(), "", "nothing has changed yet");

        // A save the server cannot be reached for: the entry waits, and the file says so.
        let file = state.join("shot.png");
        std::fs::write(&file, b"not really a png").unwrap();
        let folder = path(&["f:screenshots", "t:laptop", "t:2026"]);
        assert_eq!(drive.store(&folder, &file, "shot.png", Utc::now()).await, Ok(Stored::Queued));
        let text = prom();
        for sample in ["cimx_drive_online 0", "cimx_outbox_waiting 1", "cimx_outbox_failed 0", "cimx_uploads_failed 2", "cimx_pending_albums 0"] {
            assert!(text.lines().any(|line| line == sample), "{sample} is missing from:\n{text}");
        }
        for unknown in ["cimx_drive_mounted", "cimx_renames_in_flight", "cimx_hunt_findings", "cimx_describe"] {
            assert!(!text.contains(unknown), "the drive does not know {unknown}");
        }
        assert!(text.contains("# HELP cimx_outbox_waiting ") && text.contains("# TYPE cimx_outbox_waiting gauge"));
        assert_eq!(std::fs::read_dir(&state).unwrap().flatten().filter(|entry| entry.file_name().to_string_lossy().ends_with(".part")).count(), 0, "no temporary file stays");

        // An album made in the tree, once the server is thought to answer again (the drain this starts waits for the
        // test's next await).
        drive.connection(true);
        assert!(prom().contains("cimx_drive_online 1\n"));
        assert_eq!(drive.make_folder(&path(&["f:photos"]), "Party"), Ok("p:party".to_owned()));
        assert!(prom().contains("cimx_pending_albums 1\n"));

        // The file cannot be replaced (a folder is in its place): the operation still succeeds.
        std::fs::remove_file(state.join("cimx.prom")).unwrap();
        std::fs::create_dir(state.join("cimx.prom")).unwrap();
        assert_eq!(drive.make_folder(&path(&["f:photos"]), "Other"), Ok("p:other".to_owned()));
        assert!(drive.list(&path(&["f:photos"])).await.unwrap().folders.iter().any(|folder| folder.key == "p:other"));
    }

    fn stack_info(id: &str, members: &[&str]) -> StackInfo {
        StackInfo { id: id.into(), lead: members[0].into(), lead_name: "lake_1.jpg".into(), members: members.iter().map(|id| id.to_string()).collect() }
    }

    #[test]
    fn leaving_a_stack_removes_the_member_hands_on_the_lead_or_deletes_a_stack_of_one() {
        let three = stack_info("st", &["s1", "s2", "s3"]);
        assert_eq!(leaving(&three, "s2"), [StackCall::Remove("st".into(), "s2".into())]);
        assert_eq!(leaving(&three, "s1"), [StackCall::Lead("st".into(), "s2".into()), StackCall::Remove("st".into(), "s1".into())], "the Gallery refuses to remove a lead");
        assert_eq!(leaving(&stack_info("st", &["s1", "s2"]), "s2"), [StackCall::Delete("st".into())]);
        assert_eq!(joined(&three, "new"), ["s1", "s2", "s3", "new"], "a picture joining takes the next number");
        assert_eq!(joined(&three, "s3"), ["s1", "s2", "s3"]);
    }

    #[test]
    fn renaming_a_stack_folder_renames_its_lead_keeping_number_and_extension() {
        assert_eq!(renamed_lead("lake_mountains_1.jpg", "alps").as_deref(), Some("alps_1.jpg"));
        assert_eq!(renamed_lead("img_0001.jpg", "alps").as_deref(), Some("alps.jpg"));
        assert_eq!(renamed_lead("noext_1", "alps").as_deref(), Some("alps_1"));
        for refused in ["", ".hidden", "a/b", " alps"] {
            assert_eq!(renamed_lead("lake_1.jpg", refused), None, "{refused:?}");
        }
    }

    fn stacked_library() -> Library {
        let mut library = library_with_album("Trip");
        library.albums.clear();
        for (id, name) in [("s1", "lake_1.jpg"), ("s2", "lake_2.jpg"), ("s3", "lake_3.jpg")] {
            let mut picture = library.pictures["p1"].clone();
            picture.asset.id = id.into();
            picture.asset.original_file_name = name.into();
            library.pictures.insert(id.into(), picture);
        }
        library.stacks = vec![stack_info("st", &["s1", "s2", "s3"])];
        library
    }

    #[tokio::test]
    async fn a_stack_folder_lists_its_members_and_takes_no_new_folder() {
        let state = state();
        let drive = drive(&state);
        drive.hold(stacked_library());
        let photos = drive.list(&path(&["f:photos"])).await.unwrap();
        assert_eq!(picture_ids(&photos), ["p1"]);
        assert!(photos.folders.iter().any(|folder| folder.key == "s:st" && folder.name == "lake"));
        assert_eq!(picture_ids(&drive.list(&path(&["f:photos", "s:st"])).await.unwrap()), ["s1", "s2", "s3"]);
        assert!(drive.takes_files(&path(&["f:photos", "s:st"])), "a picture put in joins the stack");
        assert_eq!(drive.make_folder(&path(&["f:photos", "s:st"]), "inner"), Err(StoreError::NotHere), "no folder in a stack");
        assert_eq!(drive.make_folder(&path(&["f:photos"]), "Party"), Ok("p:party".to_owned()), "a folder made beside a stack is an album");
    }

    #[tokio::test]
    async fn a_picture_saved_into_a_stack_folder_offline_waits_with_its_stack_and_the_rest_is_refused() {
        let state = state();
        let drive = drive(&state);
        drive.hold(stacked_library());
        let file = state.join("lake_4.jpg");
        std::fs::write(&file, b"not really a jpeg").unwrap();
        let stack = path(&["f:photos", "s:st"]);
        assert_eq!(drive.store(&stack, &file, "lake_4.jpg", Utc::now()).await, Ok(Stored::Queued));
        let entry = std::fs::read_dir(state.join("outbox")).unwrap().flatten().find(|entry| entry.file_name().to_string_lossy().ends_with(".json")).unwrap();
        let kept: Waiting = serde_json::from_slice(&std::fs::read(entry.path()).unwrap()).unwrap();
        assert_eq!(kept.path, stack, "sent later into the same stack");
        drive.connection(false);
        let offline = |what: &str| Err(StoreError::Source(SourceError::Offline(format!("{what} needs the server"))));
        assert_eq!(drive.move_file(&stack, "s2", &path(&["f:photos"])).await, offline("moving a picture"));
        assert_eq!(drive.remove(&stack, "s2").await, offline("deleting a picture"));
        assert_eq!(drive.remove_folder(&stack).await, offline("removing a folder"));
        assert_eq!(drive.move_folder(&stack, &path(&["f:photos"]), "alps").await, offline("moving or renaming a folder"));
        assert_eq!(picture_ids(&drive.list(&stack).await.unwrap()), ["s1", "s2", "s3"], "nothing changed");
    }

    /// A server that answers the calls on stacks, the trash and the helper's renames as the Gallery does, refuses the
    /// rest (500), and keeps each request's first line and body, in order.
    async fn answering_server() -> (String, Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let kept = kept.clone();
                tokio::spawn(async move {
                    let mut received = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let (head, body) = loop {
                        let count = stream.read(&mut chunk).await.unwrap_or(0);
                        if count == 0 {
                            return;
                        }
                        received.extend_from_slice(&chunk[..count]);
                        if let Some(end) = received.windows(4).position(|window| window == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&received[..end]).into_owned();
                            let length: usize = head.to_lowercase().lines().find_map(|line| line.strip_prefix("content-length:")).and_then(|value| value.trim().parse().ok()).unwrap_or(0);
                            if received.len() >= end + 4 + length {
                                break (head, String::from_utf8_lossy(&received[end + 4..end + 4 + length]).into_owned());
                            }
                        }
                    };
                    let line = head.lines().next().unwrap_or_default().to_owned();
                    let mut words = line.split_whitespace();
                    let (method, target) = (words.next().unwrap_or_default().to_owned(), words.next().unwrap_or_default().to_owned());
                    kept.lock().unwrap().push(format!("{method} {target} {body}"));
                    let stack = |id: &str| format!(r#"{{"id":"{id}","primaryAssetId":"s1","assets":[]}}"#);
                    let (status, answer) = match (method.as_str(), target.as_str()) {
                        ("POST", "/api/stacks") => ("201 Created", stack("made")),
                        ("PUT", path) if path.starts_with("/api/stacks/") => ("200 OK", stack(path.trim_start_matches("/api/stacks/"))),
                        ("DELETE", path) if path.starts_with("/api/stacks") || path == "/api/assets" => ("204 No Content", String::new()),
                        ("POST", "/rename") => ("202 Accepted", "{}".to_owned()),
                        _ => ("500 Internal Server Error", "{}".to_owned()),
                    };
                    let response = format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}", answer.len());
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        (address, requests)
    }

    fn heard(requests: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        requests.lock().unwrap().iter().filter(|request| request.contains("/stacks") || request.contains("/api/assets ") || request.contains("/rename")).cloned().collect()
    }

    #[tokio::test]
    async fn moving_a_member_out_takes_it_out_of_the_stack_and_it_shows_where_it_lands() {
        let (server, requests) = answering_server().await;
        let state = state();
        let drive = drive_at(&server, &state);
        drive.hold(stacked_library());
        let (stack, photos) = (path(&["f:photos", "s:st"]), path(&["f:photos"]));
        drive.move_file(&stack, "s3", &photos).await.unwrap();
        assert_eq!(heard(&requests), ["DELETE /api/stacks/st/assets/s3 "]);
        assert_eq!(picture_ids(&drive.list(&photos).await.unwrap()), ["p1", "s3"]);
        assert_eq!(picture_ids(&drive.list(&stack).await.unwrap()), ["s1", "s2"]);
        // The lead leaving hands the lead on first; the stack's folder takes the new lead's name.
        requests.lock().unwrap().clear();
        drive.hold(stacked_library());
        drive.move_file(&stack, "s1", &photos).await.unwrap();
        assert_eq!(heard(&requests), [r#"PUT /api/stacks/st {"primaryAssetId":"s2"}"#, "DELETE /api/stacks/st/assets/s1 "]);
        assert!(drive.list(&photos).await.unwrap().folders.iter().any(|folder| folder.key == "s:st" && folder.name == "lake_2"));
        // Two left: one leaving ends the stack; the other shows as a plain picture too.
        requests.lock().unwrap().clear();
        drive.move_file(&stack, "s2", &photos).await.unwrap();
        assert_eq!(heard(&requests), ["DELETE /api/stacks/st "]);
        let listed = drive.list(&photos).await.unwrap();
        assert!(listed.folders.iter().all(|folder| !folder.key.starts_with("s:")));
        assert_eq!(picture_ids(&listed), ["p1", "s1", "s2", "s3"]);
    }

    #[tokio::test]
    async fn moving_a_picture_into_a_stack_folder_adds_it_as_the_last_member() {
        let (server, requests) = answering_server().await;
        let state = state();
        let drive = drive_at(&server, &state);
        drive.hold(stacked_library());
        drive.move_file(&path(&["f:photos"]), "p1", &path(&["f:photos", "s:st"])).await.unwrap();
        assert_eq!(heard(&requests), ["DELETE /api/stacks/st ", r#"POST /api/stacks {"assetIds":["s1","s2","s3","p1"]}"#]);
        let photos = drive.list(&path(&["f:photos"])).await.unwrap();
        assert!(picture_ids(&photos).is_empty());
        assert!(photos.folders.iter().any(|folder| folder.key == "s:made" && folder.name == "lake"), "made anew under the id the Gallery gave");
        assert_eq!(picture_ids(&drive.list(&path(&["f:photos", "s:made"])).await.unwrap()), ["s1", "s2", "s3", "p1"]);
    }

    #[tokio::test]
    async fn deleting_a_member_trashes_it_and_removing_the_stack_folder_keeps_the_pictures() {
        let (server, requests) = answering_server().await;
        let state = state();
        let drive = drive_at(&server, &state);
        drive.hold(stacked_library());
        let stack = path(&["f:photos", "s:st"]);
        drive.remove(&stack, "s2").await.unwrap();
        assert_eq!(heard(&requests), [r#"DELETE /api/assets {"ids":["s2"],"force":false}"#], "to the trash, never purged");
        assert_eq!(picture_ids(&drive.list(&stack).await.unwrap()), ["s1", "s3"]);
        requests.lock().unwrap().clear();
        drive.remove_folder(&stack).await.unwrap();
        assert_eq!(heard(&requests), ["DELETE /api/stacks/st "], "as an album folder: the stack goes, its pictures stay");
        assert_eq!(picture_ids(&drive.list(&path(&["f:photos"])).await.unwrap()), ["p1", "s1", "s3"]);
        // File by file: the last member deleted takes the folder with it, and removing it then is no error.
        drive.hold(stacked_library());
        requests.lock().unwrap().clear();
        for member in ["s1", "s2", "s3"] {
            drive.remove(&stack, member).await.unwrap();
        }
        assert!(drive.list(&stack).await.is_err());
        assert_eq!(drive.remove_folder(&stack).await, Ok(()));
        assert_eq!(heard(&requests).len(), 3, "three pictures to the trash, nothing else: {:?}", heard(&requests));
    }

    #[tokio::test]
    async fn renaming_a_stack_folder_renames_its_lead_through_the_helper_and_only_in_place() {
        let (server, requests) = answering_server().await;
        let state = state();
        let drive = drive_at(&server, &state);
        drive.hold(stacked_library());
        let stack = path(&["f:photos", "s:st"]);
        assert!(matches!(drive.move_folder(&stack, &path(&["f:photos"]), "alps").await, Err(StoreError::Refused(_))), "no helper, no rename");
        let _ = drive.inner.renamer.set(server.clone());
        drive.move_folder(&stack, &path(&["f:photos"]), "Alps").await.unwrap();
        assert_eq!(heard(&requests), [r#"POST /rename {"id":"s1","name":"alps_1.jpg"}"#]);
        assert_eq!(drive.move_folder(&stack, &path(&["f:photos"]), "lake").await, Ok(()), "the same name changes nothing");
        assert_eq!(drive.move_folder(&stack, &path(&["f:screenshots"]), "lake").await, Err(StoreError::NotHere), "a stack folder is not moved");
        assert_eq!(heard(&requests).len(), 1);
    }
}
