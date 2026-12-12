//! The FUSE adapter: presents the core's tree as a filesystem, read-only except for new files in the Upload folder,
//! which are staged and uploaded (ARCHITECTURE.md, "The tree", "Content", "Uploads").
//!
//! The kernel speaks inode numbers; the core speaks `NodeKey`s. The inode table translates, handing out numbers in
//! sequence for the life of the mount. Every request that needs the network runs on the tokio runtime with a
//! deadline, so a slow or unreachable server never hangs a program that touches the mount (principle 1).

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use fuser::{
    AccessFlags, BackgroundSession, IoctlFlags, ReplyIoctl, BsdFileFlags, Config, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation,
    INodeNo, LockOwner, MountOption, OpenFlags, RenameFlags, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty,
    ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, ReplyXattr, Request, TimeOrNow, WriteFlags,
};
use immich_mount_core::content::{BlockCache, ContentSource};
use immich_mount_core::settings::DEFAULT_MOUNT_NAME;
use immich_mount_core::source::{LibrarySource, SourceError, ThumbnailSource};
use immich_mount_core::tree::{Entry, EntryKind, NameMemory, NodeKey, StoreError, Tree, TreeExtension};
use immich_mount_core::folder_uploads::FolderUploads;
use immich_mount_core::uploads::{completeness, Admission, Completeness, MediaTypes, UploadError, UploadTarget, Uploaded};

use crate::caller;
use crate::i18n::tr;
use crate::seeding::{SeedFile, Seeder};
use crate::staging::{wait_for, CloseAction, PendingUpload, StagedFile, Staging, UploadResult};

/// How long a listing may take before the caller gets `EIO`.
const LISTING_DEADLINE: Duration = Duration::from_secs(10);
/// How long a listing waits for its thumbnails to be seeded before it answers anyway (SPEC.md, "Thumbnails").
const SEEDING_BUDGET: Duration = Duration::from_secs(10);
/// How long an upload may take before `close()` fails (ARCHITECTURE.md, "Uploads").
const UPLOAD_LIMIT: Duration = Duration::from_secs(30 * 60);
/// After this long, an upload is announced on the desktop.
const LONG_UPLOAD: Duration = Duration::from_secs(10);
/// How long a read may wait for its bytes before the caller gets `EIO`.
const READ_DEADLINE: Duration = Duration::from_secs(30);
/// The kernel's limit on one FUSE request, read when the mount is made (`kernel_request_limit`).
static REQUEST_LIMIT: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();

/// The kernel's limit on one FUSE request on this system, if it sets one (Linux 6.14 and later):
/// `fs.fuse.default_request_timeout`, capped by `fs.fuse.max_request_timeout`. fuser asks for no limit of its own,
/// so these apply, and past the limit the kernel aborts the whole connection: the mount dies (seen
/// in a GNOME VM on Linux 7.2).
pub fn kernel_request_limit() -> Option<Duration> {
    let read = |name: &str| {
        std::fs::read_to_string(format!("/proc/sys/fs/fuse/{name}")).ok()?.trim().parse::<u64>().ok().filter(|seconds| *seconds > 0)
    };
    let default = read("default_request_timeout")?;
    Some(Duration::from_secs(read("max_request_timeout").map_or(default, |max| default.min(max))))
}

/// `wanted`, or a `share` of the kernel's request limit less a second, whichever is shorter: a request that waits
/// in more than one place gives each its share, so no wait of ours outlasts the kernel's patience.
fn within(wanted: Duration, share: u32) -> Duration {
    match REQUEST_LIMIT.get().copied().flatten() {
        Some(limit) => wanted.min((limit.saturating_sub(Duration::from_secs(1)) / share).max(Duration::from_millis(500))),
        None => wanted,
    }
}

/// How long the kernel may cache entries and attributes.
/// Files get the same short timeout as folders: a name freed by a deletion can be given to another Asset, and the
/// kernel must not keep sending the old one's path to the old Asset for long (principle 8).
const FOLDER_TTL: Duration = Duration::from_secs(60);
const FILE_TTL: Duration = Duration::from_secs(60);
/// How long the kernel may remember that a probed name is absent (`is_probe_name`).
const NEGATIVE_TTL: Duration = Duration::from_secs(60);
/// After a listing ran past its deadline, the server is taken as not answering for this long: listings then wait at
/// most `IMPATIENT_DEADLINE`, an older listing standing in where there is one. A program that probes folder after
/// folder (rom-properties, from Files' main thread) then gets its answers in moments, not 10 s a name, when the
/// server drops requests (measured on Bazzite: Files froze for 3 minutes).
const SERVER_SILENT_FOR: Duration = Duration::from_secs(30);
const IMPATIENT_DEADLINE: Duration = Duration::from_secs(1);
/// Only a wait this long that ran out shows the server silent; a probe's or an impatient one's short wait does not.
const SILENCE_PROOF: Duration = Duration::from_secs(5);
/// Folders listed at once because a probe found no listing at hand (`is_probe_name`): rom-properties probes every
/// subfolder of a folder shown, and Albums can hold hundreds.
const PROBE_LISTINGS: usize = 4;
/// How many files of one folder a program peeks at in a row before the rest of the folder's edges are fetched ahead
/// of it (`PeekWatch`), and how close together those peeks come.
const PEEKS_BEFORE_PREFETCH: usize = 3;
const PEEK_SERIES: Duration = Duration::from_secs(10);
/// How long a folder whose edges were prefetched is remembered, so its later peeks do not start another prefetch.
const PEEK_SERIES_KEPT: Duration = Duration::from_secs(60);
/// A folder taking longer than this to list or seed is logged at `info`, with what took the time.
const SLOW_FOLDER: Duration = Duration::from_secs(1);
/// How soon after a folder is listed a listing of one of its subfolders counts as a file manager counting its items
/// (`RecentListings`).
const COUNTING_WINDOW: Duration = Duration::from_secs(3);

/// When folders were last listed, to tell a visit from a count. Files and Dolphin count the items of every subfolder of
/// a folder they show, one after another, by listing each (and Files looks up every file in it too), right after
/// listing the folder; a year opened listed all its months. A count seeds its small thumbnails ahead, in the
/// background, so the next click finds them, but makes nobody wait and fetches no previews (ARCHITECTURE.md, "Seeding
/// the freedesktop cache"). A visit taken for a count is put right by `Counted`.
#[derive(Default)]
struct RecentListings {
    listed: Mutex<HashMap<PathBuf, std::time::Instant>>,
}

impl RecentListings {
    /// Note a listing of `folder` (its path in the mount) as it starts; whether it is a count: its parent's listing,
    /// or another count in it, ended moments ago, a sibling was listed since, and it was not listed itself. A counter
    /// lists the subfolders one after another; a program opening one subfolder (a file dialog, a script) lists no
    /// sibling, and a subfolder listed again soon after (opened at once, after the file manager counted it) is a visit.
    fn is_count(&self, folder: &Path) -> bool {
        let mut listed = self.listed.lock().expect("recent listings lock");
        listed.retain(|_, at| at.elapsed() < COUNTING_WINDOW);
        let count = folder.parent().is_some_and(|parent| {
            listed.contains_key(parent) && listed.keys().any(|other| other.parent() == Some(parent) && other != folder)
        }) && !listed.contains_key(folder);
        listed.insert(folder.to_path_buf(), std::time::Instant::now());
        count
    }

    /// Note that `folder`'s listing ended: the counts of its subfolders come after it, however long it took; and a
    /// count keeps its parent's window open, since a counter lists a large folder's subfolders one at a time.
    fn ended(&self, folder: &Path, count: bool) {
        let mut listed = self.listed.lock().expect("recent listings lock");
        listed.retain(|_, at| at.elapsed() < COUNTING_WINDOW);
        let now = std::time::Instant::now();
        listed.insert(folder.to_path_buf(), now);
        if let Some(parent) = folder.parent().filter(|_| count) {
            listed.insert(parent.to_path_buf(), now);
        }
    }
}

/// How long a counted folder can still be promoted to a shown one (`Counted`).
const COUNTED_KEPT: Duration = Duration::from_secs(60);

/// Folders taken for counts, which a file manager may be showing after all: one opened at once, before the file
/// manager got round to counting it, is listed once, as a count. Files asks each file's access rights as it shows it,
/// right before it looks for the file's thumbnail, and a count asks none; so the first `access()` on a file of a
/// counted folder promotes it, seeding it as a folder shown and waiting for that (verified with the kernel tracing a
/// `gio info`: the stat, two `access()` calls, then the thumbnail paths). Dolphin's KIO asks them too.
#[derive(Default)]
struct Counted {
    folders: Mutex<HashMap<NodeKey, CountedFolder>>,
}

enum CountedFolder {
    Ahead { at: std::time::Instant, files: Vec<SeedFile> },
    Promoted(tokio::sync::watch::Receiver<bool>),
}

impl Counted {
    fn counted(&self, folder: NodeKey, files: Vec<SeedFile>) {
        let mut folders = self.folders.lock().expect("counted lock");
        folders.retain(|_, counted| match counted {
            CountedFolder::Ahead { at, .. } => at.elapsed() < COUNTED_KEPT,
            CountedFolder::Promoted(done) => !*done.borrow(),
        });
        if !matches!(folders.get(&folder), Some(CountedFolder::Promoted(_))) {
            folders.insert(folder, CountedFolder::Ahead { at: std::time::Instant::now(), files });
        }
    }

    /// The folder was listed as a visit, which is seeding it (`done`): a file manager showing it after an earlier
    /// listing took it for a count waits for that seeding at its first `access()`.
    fn visited(&self, folder: &NodeKey, done: tokio::sync::watch::Receiver<bool>) {
        let mut folders = self.folders.lock().expect("counted lock");
        if matches!(folders.get(folder), Some(CountedFolder::Ahead { .. })) {
            folders.insert(folder.clone(), CountedFolder::Promoted(done));
        }
    }

    fn holds(&self, folder: &NodeKey) -> bool {
        match self.folders.lock().expect("counted lock").get(folder) {
            Some(CountedFolder::Ahead { at, .. }) => at.elapsed() < COUNTED_KEPT,
            Some(CountedFolder::Promoted(_)) => true,
            None => false,
        }
    }

    /// The seeding an `access()` in a counted `folder` waits for: started now when the folder was only counted. Runs
    /// inside the runtime.
    fn promote<Content>(self: &Arc<Self>, folder: &NodeKey, seeder: &Arc<Seeder<Content>>) -> Option<tokio::sync::watch::Receiver<bool>>
    where
        Content: ThumbnailSource + 'static,
    {
        let mut folders = self.folders.lock().expect("counted lock");
        let files = match folders.remove(folder)? {
            CountedFolder::Promoted(done) => {
                folders.insert(folder.clone(), CountedFolder::Promoted(done.clone()));
                return Some(done);
            }
            CountedFolder::Ahead { at, files } if at.elapsed() < COUNTED_KEPT => files,
            CountedFolder::Ahead { .. } => return None,
        };
        log::debug!("{folder:?} was counted, and is being shown after all");
        let (finished, done) = tokio::sync::watch::channel(false);
        folders.insert(folder.clone(), CountedFolder::Promoted(done.clone()));
        let seeding = seeder.seed(files);
        let (registry, folder) = (self.clone(), folder.clone());
        tokio::spawn(async move {
            let _ = seeding.await;
            let _ = finished.send(true);
            let mut folders = registry.folders.lock().expect("counted lock");
            if matches!(folders.get(&folder), Some(CountedFolder::Promoted(done)) if *done.borrow()) {
                folders.remove(&folder);
            }
        });
        Some(done)
    }
}

/// Folders whose files a program is peeking at one after another: rom-properties, which Bazzite's file managers
/// load, reads the start and end of every file of a folder shown, from the file manager's main thread, so each
/// server round trip froze Files (measured on Bazzite 44: 450 photos, 1,350 requests, Files busy for 11 s). After
/// `PEEKS_BEFORE_PREFETCH` peeks the rest of the folder's edges are fetched ahead of it, several at a time
/// (`BlockCache::prefetch_edges`). A single peek (a properties dialog) prefetches nothing.
#[derive(Default)]
struct PeekWatch {
    folders: Mutex<HashMap<NodeKey, PeekSeries>>,
}

struct PeekSeries {
    started: std::time::Instant,
    files: HashSet<String>,
    prefetched: bool,
}

impl PeekWatch {
    /// Note a peek at a file of `folder`; true when the folder's series just became long enough to prefetch.
    fn note(&self, folder: &NodeKey, asset_id: &str) -> bool {
        let mut folders = self.folders.lock().expect("peek watch lock");
        folders.retain(|_, series| series.started.elapsed() < PEEK_SERIES_KEPT);
        let fresh = || PeekSeries { started: std::time::Instant::now(), files: HashSet::new(), prefetched: false };
        let series = folders.entry(folder.clone()).or_insert_with(fresh);
        if series.prefetched {
            return false;
        }
        if series.started.elapsed() > PEEK_SERIES {
            *series = fresh();
        }
        series.files.insert(asset_id.to_string());
        series.prefetched = series.files.len() >= PEEKS_BEFORE_PREFETCH;
        series.prefetched
    }
}

/// Whether a listing that waited `SILENCE_PROOF` or longer ran out within the last `SERVER_SILENT_FOR`.
#[derive(Default)]
struct ListingPatience {
    silent_since: Mutex<Option<std::time::Instant>>,
}

impl ListingPatience {
    fn deadline(&self, wanted: Duration) -> Duration {
        match *self.silent_since.lock().expect("patience lock") {
            Some(since) if since.elapsed() < SERVER_SILENT_FOR => wanted.min(IMPATIENT_DEADLINE),
            _ => wanted,
        }
    }

    fn silent(&self) {
        *self.silent_since.lock().expect("patience lock") = Some(std::time::Instant::now());
    }
}

/// Names tools probe for in every folder: Dolphin's `.directory`, GIO's `.hidden`, the trash, indexers' opt-outs,
/// and Windows' and macOS' leftovers. Their absence is cached by the kernel as a negative entry, so the next probe
/// never reaches the daemon. Only these: an album, a person or an original's file name may start with a dot too,
/// and must show as soon as Immich has it.
fn is_probe_name(name: &str) -> bool {
    const PROBED: &[&str] =
        &[".directory", ".hidden", ".Trash", ".DS_Store", ".nomedia", ".trackerignore", ".metadata_never_index", "autorun.inf", "desktop.ini", "Thumbs.db"];
    // rom-properties (Bazzite's file managers load it) probes every folder shown for extracted game discs: a Wii U
    // folder's `code/app.xml` and `title.tik`, an Xbox one's `default.xex` and `default.xbe`, in three spellings each.
    const ROM_PROPERTIES: &[&str] =
        &["code", "title.tik", "default.xex", "Default.xex", "DEFAULT.XEX", "default.xbe", "Default.xbe", "DEFAULT.XBE"];
    PROBED.contains(&name) || ROM_PROPERTIES.contains(&name) || name.starts_with(".Trash-") || name.starts_with("._")
}

/// Files the mount answers itself, at its root; all but the volume information and the folder's icon are empty.
const VIRTUAL_FILES: &[&str] = &[VOLUME_INFO, DIRECTORY, ".nomedia", ".trackerignore"];
/// GVfs's volume information: Files and Dolphin show the mount under its `Name`, the drive's name (`mount.name`), and
/// GVfs gives its full-colour icon the `Icon` (ARCHITECTURE.md, "The drive's icon").
const VOLUME_INFO: &str = ".xdg-volume-info";
/// KDE's folder settings: Dolphin draws the mount's folder with its `Icon`, where previews of remote folders are on
/// (KDE counts the mount as remote).
const DIRECTORY: &str = ".directory";
const DIRECTORY_TEXT: &str = "[Desktop Entry]\nIcon=dev.hviid.ImmichMount\n";

fn volume_info(drive_name: &str) -> Arc<str> {
    format!("[Volume Info]\nName={drive_name}\nIcon=dev.hviid.ImmichMount\n").into()
}

/// What an inode stands for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum MountNode {
    Tree(NodeKey),
    Virtual(&'static str),
    /// A file being written into Upload, by its staging id.
    Staged(u64),
}

#[derive(Debug, Clone)]
struct InodeRecord {
    node: MountNode,
    kind: EntryKind,
    /// Where it appears, relative to the mount point.
    path: PathBuf,
    lookups: u64,
}

/// The two-way table between inode numbers and nodes.
struct InodeTable {
    by_node: HashMap<MountNode, u64>,
    by_inode: HashMap<u64, InodeRecord>,
    next_inode: u64,
}

impl InodeTable {
    fn new() -> Self {
        let root = MountNode::Tree(NodeKey::Root);
        let mut table = InodeTable { by_node: HashMap::new(), by_inode: HashMap::new(), next_inode: 2 };
        table.by_node.insert(root.clone(), INodeNo::ROOT.0);
        table.by_inode.insert(INodeNo::ROOT.0, InodeRecord { node: root, kind: EntryKind::Folder, path: PathBuf::new(), lookups: 1 });
        table
    }

    /// The inode for a node, creating it if needed, and refreshing its attributes and path.
    fn assign(&mut self, node: MountNode, kind: EntryKind, path: PathBuf, add_lookup: bool) -> u64 {
        let inode = match self.by_node.get(&node) {
            Some(inode) => *inode,
            None => {
                let inode = self.next_inode;
                self.next_inode += 1;
                self.by_node.insert(node.clone(), inode);
                self.by_inode.insert(inode, InodeRecord { node, kind: kind.clone(), path: path.clone(), lookups: 0 });
                inode
            }
        };
        if let Some(record) = self.by_inode.get_mut(&inode) {
            record.kind = kind;
            record.path = path;
            if add_lookup {
                record.lookups += 1;
            }
        }
        inode
    }

    /// Point an inode at another node (a picture opened to be overwritten becomes its staged new version).
    fn rebind(&mut self, inode: u64, node: MountNode, kind: EntryKind) {
        if let Some(record) = self.by_inode.get_mut(&inode) {
            self.by_node.remove(&record.node);
            record.node = node.clone();
            record.kind = kind;
            self.by_node.insert(node, inode);
        }
    }

    fn record(&self, inode: u64) -> Option<InodeRecord> {
        self.by_inode.get(&inode).cloned()
    }

    fn forget(&mut self, inode: u64, count: u64) {
        if inode == INodeNo::ROOT.0 {
            return;
        }
        let drop_it = match self.by_inode.get_mut(&inode) {
            Some(record) => {
                record.lookups = record.lookups.saturating_sub(count);
                record.lookups == 0
            }
            None => false,
        };
        if drop_it {
            if let Some(record) = self.by_inode.remove(&inode) {
                self.by_node.remove(&record.node);
            }
        }
    }
}

/// Tell the extension which picture a file written under `name` replaces, when the folder lists one of that name.
fn note_replaced(replacer: Option<&(Arc<dyn TreeExtension>, Vec<String>)>, entries: &[Entry], name: &str) {
    let Some((extension, path)) = replacer else { return };
    if let Some(EntryKind::File { asset_id, .. }) = entries.iter().find(|entry| entry.name == name).map(|entry| &entry.kind) {
        extension.replacing(path, name, asset_id);
    }
}

/// List a folder in a task of its own, waiting at most `LISTING_DEADLINE`. A listing that outlives the deadline
/// still finishes and fills the tree's cache, so a slow, large folder answers on a later visit instead of starting
/// over every time. A listing past its freshness window is answered at once and refreshed in the background
/// (ARCHITECTURE.md, "Freshness"): the next visit shows the fresh one.
async fn list_detached<Library, Names>(
    tree: Arc<Tree<Library, Names>>,
    key: NodeKey,
    deadline: Duration,
    patience: &ListingPatience,
) -> Result<Result<Vec<Entry>, SourceError>, tokio::time::error::Elapsed>
where
    Library: LibrarySource + 'static,
    Names: NameMemory + 'static,
{
    let (fetching_tree, fetching_key) = (tree.clone(), key.clone());
    if let Some(entries) = tree.expired_listing(&key) {
        tokio::spawn(async move {
            if let Err(error) = fetching_tree.list(&fetching_key).await {
                log::debug!("refreshing a folder in the background failed: {error}");
            }
        });
        return Ok(Ok(entries));
    }
    let listing = tokio::spawn(async move { fetching_tree.list(&fetching_key).await });
    let deadline = patience.deadline(deadline);
    // Every listing that fails says why: a program sees only the error number.
    match tokio::time::timeout(deadline, listing).await {
        // A listing that comes in time does not end the silence early: most come from what the daemon holds already
        // (the root, the sections, fresh folders), which says nothing of the server.
        Ok(Ok(Ok(entries))) => Ok(Ok(entries)),
        Ok(Ok(Err(SourceError::NotFound))) => Ok(Err(SourceError::NotFound)),
        Ok(Ok(Err(error))) => {
            log::warn!("listing {} failed: {error}", key.storage_key());
            Ok(Err(error))
        }
        Ok(Err(failure)) => {
            log::warn!("listing {} failed: the listing task failed: {failure}", key.storage_key());
            Ok(Err(SourceError::Protocol(format!("the listing task failed: {failure}"))))
        }
        // Past the deadline an older listing, if there is one, beats an error (a server that drops packets).
        Err(elapsed) => {
            if deadline >= SILENCE_PROOF {
                patience.silent();
            }
            match tree.stale_listing(&key) {
                Some(entries) => {
                    log::info!("listing {} took over {} ms; an earlier listing answers", key.storage_key(), deadline.as_millis());
                    Ok(Ok(entries))
                }
                None => {
                    log::warn!("listing {} took over {} ms and no earlier listing is at hand: the caller gets EIO", key.storage_key(), deadline.as_millis());
                    Err(elapsed)
                }
            }
        }
    }
}

/// List a folder in the background for a probe that found no listing at hand: once however many probes ask, and at
/// most `PROBE_LISTINGS` folders at a time, so a folder of hundreds of albums does not ask for them all at once.
fn list_for_probe<Library, Names>(
    tree: Arc<Tree<Library, Names>>,
    folder: NodeKey,
    listings: Arc<Mutex<HashSet<NodeKey>>>,
    budget: Arc<tokio::sync::Semaphore>,
) where
    Library: LibrarySource + 'static,
    Names: NameMemory + 'static,
{
    if !listings.lock().expect("probe listings lock").insert(folder.clone()) {
        return;
    }
    tokio::spawn(async move {
        if let Ok(_permit) = budget.acquire().await {
            if let Err(error) = tree.list(&folder).await {
                log::debug!("listing {folder:?} for a probe failed: {error}");
            }
        }
        listings.lock().expect("probe listings lock").remove(&folder);
    });
}

/// The error code a program sees for each kind of source failure (SPEC.md, "Errors").
pub fn errno_for(error: &SourceError) -> Errno {
    match error {
        SourceError::NotFound => Errno::ENOENT,
        SourceError::SignedOut | SourceError::MissingPermission(_) => Errno::EACCES,
        SourceError::Offline(_) | SourceError::Busy | SourceError::Protocol(_) | SourceError::Changed => Errno::EIO,
    }
}

/// The filesystem served to the kernel.
pub struct ImmichFilesystem<Library, Names, Content> {
    tree: Arc<Tree<Library, Names>>,
    content: Arc<BlockCache<Content>>,
    inodes: Arc<Mutex<InodeTable>>,
    runtime: tokio::runtime::Handle,
    owner_uid: u32,
    owner_gid: u32,
    /// The volume information's text, with the drive's name.
    volume_info: Arc<str>,
    mounted_at: SystemTime,
    generation: Generation,
    thumbnails: Option<ThumbnailSetup<Content>>,
    uploads: Option<UploadSetup<Content>>,
    /// The listing each open folder reads its pages from, taken with its first page, so a change between pages never
    /// skips or repeats an entry (a `cp -r` of a large folder while Immich changes it).
    listings: Arc<Mutex<HashMap<u64, Arc<Listing>>>>,
    next_folder_handle: AtomicU64,
    listing_patience: Arc<ListingPatience>,
    peeks: Arc<PeekWatch>,
    recent_listings: Arc<RecentListings>,
    counted: Arc<Counted>,
    /// Folders being listed because a probe found no listing at hand, and how many such listings may run at once.
    probe_listings: Arc<Mutex<HashSet<NodeKey>>>,
    probe_listing_budget: Arc<tokio::sync::Semaphore>,
    /// How many library files are open, which the daemon waits on before it restarts into an upgrade.
    open_files: Arc<AtomicUsize>,
}

/// The handle of an open library file: one value for all of them, since reads go by inode, kept apart from the
/// staged files' handles so `release` can count it.
const LIBRARY_FILE_HANDLE: u64 = u64::MAX;

/// One folder's entries as `readdir` hands them out: inode, type and name, `.` and `..` first.
type Listing = Vec<(u64, FileType, String)>;

/// Uploads through the Upload folder (SPEC.md, "Uploads").
struct UploadSetup<Content> {
    staging: Arc<Staging>,
    media: Arc<MediaTypes>,
    target: Arc<Content>,
    /// The folders copied into Upload, followed for their albums (`crate::folders`).
    folders: Arc<Mutex<FolderUploads>>,
}

/// Seeding and the safety net (SPEC.md, "Thumbnails").
struct ThumbnailSetup<Content> {
    seeder: Arc<Seeder<Content>>,
    /// The paths file managers reach the mount by: resolved, and as configured where home is reached through a
    /// symlink. A thumbnail is found by its URI, so each gets its own seed.
    mount_points: Vec<PathBuf>,
    safety_net: bool,
}

impl<Library, Names, Content> ImmichFilesystem<Library, Names, Content>
where
    Library: LibrarySource + 'static,
    Names: NameMemory + 'static,
    Content: ContentSource + 'static,
{
    pub fn new(tree: Arc<Tree<Library, Names>>, content: Arc<BlockCache<Content>>, runtime: tokio::runtime::Handle) -> Self {
        let mounted_at = SystemTime::now();
        let generation = mounted_at.duration_since(SystemTime::UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or(1).max(1);
        ImmichFilesystem {
            tree,
            content,
            inodes: Arc::new(Mutex::new(InodeTable::new())),
            runtime,
            owner_uid: unsafe { libc::getuid() },
            owner_gid: unsafe { libc::getgid() },
            volume_info: volume_info(DEFAULT_MOUNT_NAME),
            mounted_at,
            generation: Generation(generation),
            thumbnails: None,
            uploads: None,
            listings: Arc::new(Mutex::new(HashMap::new())),
            listing_patience: Arc::default(),
            peeks: Arc::default(),
            recent_listings: Arc::default(),
            counted: Arc::default(),
            probe_listings: Arc::default(),
            probe_listing_budget: Arc::new(tokio::sync::Semaphore::new(PROBE_LISTINGS)),
            next_folder_handle: AtomicU64::new(1),
            open_files: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// The count of open library files, for the daemon to read once the filesystem is mounted.
    pub fn open_files(&self) -> Arc<AtomicUsize> {
        self.open_files.clone()
    }

    /// Accept new files in Upload, staged in `staging` and uploaded to `target` on close.
    /// The name file managers show for the mount (`mount.name`).
    pub fn with_drive_name(mut self, name: &str) -> Self {
        self.volume_info = volume_info(name);
        self
    }

    pub fn with_uploads(mut self, staging: Arc<Staging>, media: MediaTypes, target: Arc<Content>, folders: Arc<Mutex<FolderUploads>>) -> Self {
        self.uploads = Some(UploadSetup { staging, media: Arc::new(media), target, folders });
        self
    }

    /// Seed thumbnails for the folders listed, and keep thumbnailers away from originals when `safety_net` is on.
    pub fn with_thumbnails(mut self, seeder: Arc<Seeder<Content>>, mount_points: &[PathBuf], safety_net: bool) -> Self {
        self.thumbnails = Some(ThumbnailSetup { seeder, mount_points: mount_points.to_vec(), safety_net });
        self
    }

    fn attributes(&self, inode: u64, node: &MountNode, kind: &EntryKind) -> FileAttr {
        self.snapshot().attributes(inode, node, kind)
    }

    fn staged_attributes(&self, inode: u64, id: u64, file: &StagedFile) -> FileAttr {
        self.attributes(inode, &MountNode::Staged(id), &staged_kind(file))
    }

    /// The error for changing something other than the files being uploaded: in Upload, what it does not take (a
    /// folder, a link) is not permitted; everywhere else the mount is a read-only view of the library.
    fn refusal(&self, folder: &NodeKey) -> Errno {
        if self.takes_files(folder) { Errno::EPERM } else { Errno::EROFS }
    }

    /// Whether new files may be put into `folder`: Upload and the folders copied into it, and an extension's folders
    /// that take files. Never without uploads.
    fn takes_files(&self, folder: &NodeKey) -> bool {
        self.uploads.is_some()
            && match folder {
                NodeKey::Extension(path) => self.tree.extension().is_some_and(|extension| extension.takes_files(path)),
                other => is_upload_folder(other),
            }
    }

    /// The extension, with the key path of `folder` when it lays that folder out (the root included).
    fn extension_at(&self, folder: &NodeKey) -> Option<(Arc<dyn TreeExtension>, Vec<String>)> {
        let extension = self.tree.extension()?.clone();
        match folder {
            NodeKey::Root => Some((extension, Vec::new())),
            NodeKey::Extension(path) => Some((extension, path.clone())),
            _ => None,
        }
    }

    /// A picture opened to be overwritten, in a folder whose extension takes new versions: a staged file of the same
    /// name takes the inode's place, and the extension learns which picture it replaces. None where that does not apply.
    fn open_new_version(&self, inode: u64, record: Option<&InodeRecord>) -> Option<Result<u64, Errno>> {
        let InodeRecord { node: MountNode::Tree(NodeKey::Asset { parent, asset_id }), path, .. } = record? else { return None };
        let uploads = self.uploads.as_ref()?;
        let (extension, folder_path) = self.extension_at(parent).filter(|(extension, path)| extension.replaces(path))?;
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else { return Some(Err(Errno::EINVAL)) };
        if uploads.staging.find(parent, name).is_some() {
            return Some(Err(Errno::EBUSY));
        }
        let (id, handle) = match uploads.staging.create(parent, name, false) {
            Ok(created) => created,
            Err(error) => {
                log::warn!("could not stage a new version of {name}: {error}");
                return Some(Err(Errno::EIO));
            }
        };
        let Some(file) = uploads.staging.get(id) else { return Some(Err(Errno::EIO)) };
        extension.replacing(&folder_path, name, asset_id);
        note_folder(&uploads.folders, parent, FolderUploads::touched);
        self.inodes.lock().expect("inode table lock").rebind(inode, MountNode::Staged(id), staged_kind(&file));
        Some(Ok(handle))
    }

    fn parent_folder(&self, parent: INodeNo) -> Result<(NodeKey, PathBuf), Errno> {
        match self.inodes.lock().expect("inode table lock").record(parent.0) {
            Some(InodeRecord { node: MountNode::Tree(key), kind: EntryKind::Folder, path, .. }) => Ok((key, path)),
            Some(_) => Err(Errno::ENOTDIR),
            None => Err(Errno::ENOENT),
        }
    }

    fn spawn<Work>(&self, work: Work)
    where
        Work: Future<Output = ()> + Send + 'static,
    {
        self.runtime.spawn(work);
    }
}

/// Whether a folder takes new files: Upload, and the folders copied into it. Photos and its date folders are views
/// built from each photo's own date, where a dropped file could not stay where it was put.
fn is_upload_folder(node: &NodeKey) -> bool {
    node.upload_path().is_some()
}

/// Seconds since the epoch, the folder uploads' clock.
pub(crate) fn seconds_now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// Tell the folder uploads about a folder below Upload; files directly in Upload are no copy of a folder.
fn note_folder(folders: &Mutex<FolderUploads>, folder: &NodeKey, note: impl FnOnce(&mut FolderUploads, &[String], u64)) {
    if let Some(path) = folder.upload_path().filter(|path| !path.is_empty()) {
        note(&mut folders.lock().expect("folder uploads lock"), path, seconds_now());
    }
}

fn staged_kind(file: &StagedFile) -> EntryKind {
    EntryKind::File { asset_id: String::new(), size: Some(file.size), modified: chrono::DateTime::<chrono::Utc>::from(file.modified) }
}

/// The entry named `name` in an extension's folder, from its listing.
async fn entry_named<Library, Names>(tree: Arc<Tree<Library, Names>>, folder: NodeKey, name: &str, patience: &ListingPatience) -> Result<Entry, Errno>
where
    Library: LibrarySource + 'static,
    Names: NameMemory + 'static,
{
    let named = tree.clone();
    match list_detached(tree, folder.clone(), within(LISTING_DEADLINE, 1), patience).await {
        Ok(Ok(entries)) => named.named_entry(&folder, entries, name).ok_or(Errno::ENOENT),
        Ok(Err(error)) => Err(errno_for(&error)),
        Err(_) => Err(Errno::EIO),
    }
}

/// Everything an extension laid out is read again: a folder changed, and with it any number of listings.
fn forget_extension<Library: LibrarySource, Names: NameMemory>(tree: &Tree<Library, Names>) {
    tree.apply_changes(&immich_mount_core::source::LibraryChanges { everything: true, ..Default::default() });
}

/// The error a program sees for what an extension refused, logged with the reason: a program sees only the number.
fn refused(what: &str, error: &StoreError) -> Errno {
    log::warn!("{what} refused: {error}");
    errno_for_store(error)
}

/// The error a program sees for a file or folder an extension did not take.
fn errno_for_store(error: &StoreError) -> Errno {
    match error {
        StoreError::NotHere => Errno::EPERM,
        StoreError::Exists | StoreError::Duplicate => Errno::EEXIST,
        StoreError::Rejected(_) => Errno::ENOTSUP,
        StoreError::Source(source) => errno_for(source),
        StoreError::LocalFile(_) => Errno::EIO,
        StoreError::Refused(_) => Errno::EPERM,
    }
}

/// The error a program sees on `close()` for a failed upload.
fn errno_for_upload(error: &UploadError) -> Errno {
    match error {
        UploadError::Source(source) => errno_for(source),
        UploadError::TrashedDuplicate => Errno::EEXIST,
        UploadError::Rejected(_) => Errno::ENOTSUP,
        UploadError::LocalFile(_) => Errno::EIO,
    }
}

/// Upload a staged file if it has something to upload, within `UPLOAD_LIMIT`. On success the timeline is read again,
/// so the new Asset shows in its date folder.
/// Upload a staged file within `UPLOAD_LIMIT` and hand the result to every waiting close. A file whose own structure
/// says it was cut short (a cancelled copy) is refused before a byte is sent. On success the timeline is read again,
/// so the new Asset shows in its date folder; a long upload or a failure is told on the desktop.
async fn run_upload<Content, Library, Names>(
    target: Arc<Content>,
    staging: Arc<Staging>,
    tree: Arc<Tree<Library, Names>>,
    folders: Arc<Mutex<FolderUploads>>,
    pending: PendingUpload,
) -> UploadResult
where
    Content: UploadTarget + 'static,
    Library: LibrarySource + 'static,
    Names: NameMemory + 'static,
{
    let name = pending.name.clone();
    let path = pending.path.clone();
    let judged = tokio::task::spawn_blocking(move || completeness(&path)).await;
    if matches!(judged, Ok(Ok(Completeness::Truncated))) {
        log::warn!("not uploading {name}: the file ends before its own structure does (a cancelled or broken copy)");
        crate::notify::notify_in_background(tr("Not uploaded: {name}").replace("{name}", &name), tr("The file is incomplete, as if its copy was cancelled.").to_owned());
        note_folder(&folders, &pending.folder, FolderUploads::not_uploaded);
        staging.finish_cut_short(pending);
        return Err(libc::EIO);
    }
    let modified = chrono::DateTime::<chrono::Utc>::from(pending.modified);
    // The close waits for the upload, so the kernel's request limit, where set, bounds it too.
    let limit = within(UPLOAD_LIMIT, 1);
    // A file put into an extension's folder is the extension's to store: uploaded with that folder's place, or kept
    // for later while the server cannot be reached.
    if let (NodeKey::Extension(folder_path), Some(extension)) = (&pending.folder, tree.extension()) {
        let result = match tokio::time::timeout(limit, extension.store(folder_path, &pending.path, &pending.name, modified)).await {
            Ok(Ok(stored)) => {
                log::info!("{name}: {stored:?}");
                tree.invalidate(&pending.folder);
                Ok(())
            }
            Ok(Err(error)) => {
                log::warn!("{name} was not stored: {error}");
                Err(errno_for_store(&error).code())
            }
            Err(_) => {
                log::warn!("storing {name} took longer than {} s", limit.as_secs());
                Err(libc::EIO)
            }
        };
        staging.finish_upload(pending, result);
        return result;
    }
    let outcome = {
        let upload = target.upload(&pending.path, &pending.name, modified);
        tokio::pin!(upload);
        // Files waits with its progress bar at 100% while the upload runs; say why when it takes a while.
        tokio::select! {
            outcome = tokio::time::timeout(limit, &mut upload) => outcome,
            () = tokio::time::sleep(LONG_UPLOAD), if limit > LONG_UPLOAD => {
                crate::notify::notify_in_background(
                    tr("Uploading {name} to Immich").replace("{name}", &name),
                    tr("The copy finishes once Immich has the file.").to_owned(),
                );
                tokio::time::timeout(limit - LONG_UPLOAD, &mut upload).await
            }
        }
    };
    let result = match outcome {
        Ok(Ok(uploaded)) => {
            note_folder(&folders, &pending.folder, |folders, path, now| folders.uploaded(path, uploaded.asset_id(), now));
            match uploaded {
                Uploaded::Created(_) => log::info!("uploaded {name}"),
                Uploaded::Restored(_) => {
                    log::info!("{name} was in Immich's trash; restored");
                    let summary = tr("Restored from the trash: {name}").replace("{name}", &name);
                    crate::notify::notify_once_in_a_while("restored", &summary, tr("Immich had this photo in its trash, and copying it in brought it back.")).await;
                }
                Uploaded::AlreadyInLibrary(_) => {
                    log::info!("{name} is already in the library");
                    let body = tr("Immich has this photo already, so nothing was added.");
                    let summary = tr("Already in Immich: {name}").replace("{name}", &name);
                    crate::notify::notify_once_in_a_while("already-in-library", &summary, body).await;
                }
            }
            tree.forget_timeline();
            Ok(())
        }
        Ok(Err(error)) => {
            log::warn!("upload of {name} failed: {error}");
            let body = tr("{error}. The file is kept in {folder}.")
                .replace("{error}", &error.to_string())
                .replace("{folder}", &staging.kept_directory().display().to_string());
            crate::notify::notify_once_in_a_while(&format!("failed:{error}"), &tr("Not uploaded: {name}").replace("{name}", &name), &body).await;
            Err(errno_for_upload(&error).code())
        }
        Err(_) if limit < UPLOAD_LIMIT => {
            log::warn!("upload of {name} stopped after {} s, the kernel's limit on one FUSE request", limit.as_secs());
            crate::notify::notify_in_background(
                tr("Not uploaded: {name}").replace("{name}", &name),
                tr("This computer lets a file operation take at most {seconds} seconds (fs.fuse.default_request_timeout). Set it to 0 for longer uploads. The file is kept in {folder}.")
                    .replace("{seconds}", &REQUEST_LIMIT.get().copied().flatten().map_or(0, |limit| limit.as_secs()).to_string())
                    .replace("{folder}", &staging.kept_directory().display().to_string()),
            );
            Err(libc::EIO)
        }
        Err(_) => {
            log::warn!("upload of {name} took longer than {} minutes", UPLOAD_LIMIT.as_secs() / 60);
            crate::notify::notify_in_background(
                tr("Not uploaded: {name}").replace("{name}", &name),
                tr("The upload took too long. The file is kept in {folder}.")
                    .replace("{folder}", &staging.kept_directory().display().to_string()),
            );
            Err(libc::EIO)
        }
    };
    if result.is_err() {
        note_folder(&folders, &pending.folder, FolderUploads::not_uploaded);
    }
    staging.finish_upload(pending, result);
    result
}

fn ttl_for(kind: &EntryKind) -> Duration {
    match kind {
        EntryKind::Folder => FOLDER_TTL,
        EntryKind::File { .. } => FILE_TTL,
    }
}

impl<Library, Names, Content> Filesystem for ImmichFilesystem<Library, Names, Content>
where
    Library: LibrarySource + 'static,
    Names: NameMemory + 'static,
    Content: ContentSource + ThumbnailSource + UploadTarget + 'static,
{
    fn lookup(&self, _request: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let Some(parent_record) = self.inodes.lock().expect("inode table lock").record(parent.0) else {
            return reply.error(Errno::ENOENT);
        };
        let MountNode::Tree(parent_key) = parent_record.node else {
            return reply.error(Errno::ENOTDIR);
        };
        let Some(name) = name.to_str().map(str::to_string) else {
            return reply.error(Errno::ENOENT);
        };
        if let Some((id, file)) = self.uploads.as_ref().and_then(|uploads| uploads.staging.find(&parent_key, &name)) {
            let node = MountNode::Staged(id);
            let inode = self.inodes.lock().expect("inode table lock").assign(node, staged_kind(&file), parent_record.path.join(&name), true);
            return reply.entry(&Duration::ZERO, &self.staged_attributes(inode, id, &file), self.generation);
        }
        if let Some(key) = self.uploads.as_ref().and_then(|uploads| uploads.staging.look_up_folder(&parent_key, &name)) {
            let node = MountNode::Tree(key);
            let inode = self.inodes.lock().expect("inode table lock").assign(node.clone(), EntryKind::Folder, parent_record.path.join(&name), true);
            return reply.entry(&Duration::ZERO, &self.attributes(inode, &node, &EntryKind::Folder), self.generation);
        }
        if parent_key == NodeKey::Root {
            if let Some(virtual_name) = VIRTUAL_FILES.iter().find(|file_name| **file_name == name) {
                let node = MountNode::Virtual(virtual_name);
                let kind = EntryKind::Folder;
                let inode = self.inodes.lock().expect("inode table lock").assign(node.clone(), kind.clone(), PathBuf::from(&name), true);
                return reply.entry(&FILE_TTL, &self.attributes(inode, &node, &kind), self.generation);
            }
        }
        let tree = self.tree.clone();
        let inodes = self.inodes.clone();
        let filesystem = self.snapshot();
        let path = parent_record.path.join(&name);
        let folder = MountNode::Tree(parent_key.clone());
        let patience = self.listing_patience.clone();
        let probe = is_probe_name(&name);
        let probing = probe.then(|| (self.probe_listings.clone(), self.probe_listing_budget.clone()));
        self.spawn(async move {
            // A probe never waits for the server. Programs probe every folder they show, from their main thread
            // (rom-properties looks for game discs in each subfolder of the folder shown), so a probe is answered
            // from the listing at hand; without one it is answered absent while the folder is listed in the
            // background, ready for its visit.
            let named = tree.clone();
            let found = if let Some((listings, budget)) = probing {
                match tree.stale_listing(&parent_key) {
                    Some(entries) => Ok(Ok(named.named_entry(&parent_key, entries, &name))),
                    None => {
                        list_for_probe(tree, parent_key, listings, budget);
                        // Not remembered: once listed, the folder may hold the name after all.
                        return reply.error(Errno::ENOENT);
                    }
                }
            } else {
                list_detached(tree, parent_key.clone(), within(LISTING_DEADLINE, 1), &patience)
                    .await
                    .map(|listing| listing.map(|entries| named.named_entry(&parent_key, entries, &name)))
            };
            match found {
                Ok(Ok(Some(entry))) => {
                    let node = MountNode::Tree(entry.node.clone());
                    let inode = inodes.lock().expect("inode table lock").assign(node.clone(), entry.kind.clone(), path, true);
                    reply.entry(&ttl_for(&entry.kind), &filesystem.attributes(inode, &node, &entry.kind), filesystem.generation);
                }
                // A negative entry (node id 0) is `ENOENT` that the kernel remembers.
                Ok(Ok(None)) if probe => {
                    reply.entry(&NEGATIVE_TTL, &filesystem.attributes(0, &folder, &EntryKind::Folder), filesystem.generation)
                }
                Ok(Ok(None)) => reply.error(Errno::ENOENT),
                Ok(Err(error)) => reply.error(errno_for(&error)),
                Err(_) => reply.error(Errno::EIO),
            }
        });
    }

    fn forget(&self, _request: &Request, inode: INodeNo, lookups: u64) {
        self.inodes.lock().expect("inode table lock").forget(inode.0, lookups);
    }

    fn getattr(&self, _request: &Request, inode: INodeNo, _handle: Option<FileHandle>, reply: ReplyAttr) {
        let record = self.inodes.lock().expect("inode table lock").record(inode.0);
        if let Some(InodeRecord { node: MountNode::Staged(id), .. }) = record {
            return match self.uploads.as_ref().and_then(|uploads| uploads.staging.get(id)) {
                Some(file) => reply.attr(&Duration::ZERO, &self.staged_attributes(inode.0, id, &file)),
                None => reply.error(Errno::ENOENT),
            };
        }
        match record {
            Some(record) => reply.attr(&ttl_for(&record.kind), &self.attributes(inode.0, &record.node, &record.kind)),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn open(&self, request: &Request, inode: INodeNo, flags: OpenFlags, reply: ReplyOpen) {
        let record = self.inodes.lock().expect("inode table lock").record(inode.0);
        let access_mode = flags.0 & libc::O_ACCMODE;
        if let Some(InodeRecord { node: MountNode::Staged(id), .. }) = record {
            // Every open of a staged file gets its own handle, which knows whether it may write.
            return match self.uploads.as_ref().and_then(|uploads| uploads.staging.open(id, access_mode != libc::O_RDONLY)) {
                Some(handle) => reply.opened(FileHandle(handle), FopenFlags::empty()),
                None => reply.error(Errno::ENOENT),
            };
        }
        // The library's files are read-only views; only what is being uploaded (above) may be written, and a picture of
        // an extension that takes new versions, opened to be written from its start: the new bytes are staged under its
        // name and go up at close as a new version of it.
        if access_mode != libc::O_RDONLY {
            if flags.0 & libc::O_TRUNC != 0 {
                if let Some(opened) = self.open_new_version(inode.0, record.as_ref()) {
                    return match opened {
                        Ok(handle) => reply.opened(FileHandle(handle), FopenFlags::empty()),
                        Err(errno) => reply.error(errno),
                    };
                }
            }
            return reply.error(Errno::EROFS);
        }
        if inode.0 != INodeNo::ROOT.0 {
            if let Some(indexer) = caller::indexer(request.pid()) {
                log::debug!("refusing an original to the indexer {indexer}");
                return reply.error(Errno::EIO);
            }
        }
        if self.thumbnails.as_ref().is_some_and(|thumbnails| thumbnails.safety_net) && inode.0 != INodeNo::ROOT.0 {
            if let Some(thumbnailer) = caller::thumbnailer(request.pid()) {
                log::debug!("refusing an original to the thumbnailer {thumbnailer}");
                return reply.error(Errno::EIO);
            }
        }
        match self.inodes.lock().expect("inode table lock").record(inode.0) {
            Some(record) if !matches!(record.kind, EntryKind::Folder) || matches!(record.node, MountNode::Virtual(_)) => {
                // The kernel keeps its pages of the file from an earlier open, unless the original changed since.
                let keep = match &record.kind {
                    EntryKind::File { asset_id, .. } => {
                        // Each open starts its own run of reads, so a program peeking at the file again peeks.
                        self.content.forget_run(asset_id);
                        self.content.keep_page_cache(asset_id)
                    }
                    EntryKind::Folder => true,
                };
                self.open_files.fetch_add(1, Ordering::Relaxed);
                reply.opened(FileHandle(LIBRARY_FILE_HANDLE), if keep { FopenFlags::FOPEN_KEEP_CACHE } else { FopenFlags::empty() })
            }
            Some(_) => reply.error(Errno::EISDIR),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn read(
        &self,
        _request: &Request,
        inode: INodeNo,
        _handle: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let Some(record) = self.inodes.lock().expect("inode table lock").record(inode.0) else {
            return reply.error(Errno::ENOENT);
        };
        match (&record.node, &record.kind) {
            (MountNode::Staged(id), _) => match self.uploads.as_ref().map(|uploads| uploads.staging.read(*id, offset, size)) {
                Some(Ok(bytes)) => reply.data(&bytes),
                _ => reply.error(Errno::EIO),
            },
            (MountNode::Virtual(name), _) => {
                let bytes = match *name {
                    VOLUME_INFO => self.volume_info.as_bytes(),
                    DIRECTORY => DIRECTORY_TEXT.as_bytes(),
                    _ => &[],
                };
                let start = (offset as usize).min(bytes.len());
                let end = (start + size as usize).min(bytes.len());
                reply.data(&bytes[start..end]);
            }
            (node, EntryKind::File { asset_id, size: Some(total_size), .. }) => {
                let content = self.content.clone();
                let asset_id = asset_id.clone();
                let total_size = *total_size;
                // The folder the file was listed in, to read again if the listing turns out stale.
                let folder = match node {
                    MountNode::Tree(NodeKey::Asset { parent, .. }) => Some((**parent).clone()),
                    _ => None,
                };
                let tree = self.tree.clone();
                if let Some(peeked) = folder.as_ref().filter(|_| content.is_peek_read(&asset_id, total_size, offset, size)) {
                    if self.peeks.note(peeked, &asset_id) {
                        let (tree, content, peeked) = (tree.clone(), content.clone(), peeked.clone());
                        self.spawn(async move {
                            let files: Vec<(String, u64)> = tree
                                .stale_listing(&peeked)
                                .unwrap_or_default()
                                .into_iter()
                                .filter_map(|entry| match entry.kind {
                                    EntryKind::File { asset_id, size: Some(size), .. } => Some((asset_id, size)),
                                    _ => None,
                                })
                                .collect();
                            log::debug!("a program is peeking at the files of {peeked:?}; prefetching the edges of {}", files.len());
                            content.prefetch_edges(files);
                        });
                    }
                }
                self.spawn(async move {
                    let generation = content.generation(&asset_id);
                    // The fetch runs as a task of its own: past the deadline it goes on filling the cache, so on a slow
                    // link the next read finds the block instead of starting it again.
                    let fetching = {
                        let (content, asset_id) = (content.clone(), asset_id.clone());
                        tokio::spawn(async move { content.read(&asset_id, total_size, offset, size).await })
                    };
                    let outcome = match tokio::time::timeout(within(READ_DEADLINE, 1), fetching).await {
                        Ok(Ok(outcome)) => Ok(outcome),
                        Ok(Err(failure)) => Ok(Err(SourceError::Protocol(format!("the read task failed: {failure}")))),
                        Err(elapsed) => Err(elapsed),
                    };
                    match outcome {
                        Ok(Ok(bytes)) => {
                            reply.data(&bytes);
                            content.read_ahead(&asset_id, total_size, offset, bytes.len() as u64);
                            // The cache found a new version of the original: its folder may list an old size or date.
                            if let Some(folder) = folder.as_ref().filter(|_| content.generation(&asset_id) != generation) {
                                tree.invalidate(folder);
                            }
                        }
                        Ok(Err(error)) => {
                            // Gone from Immich, or another size than listed: the folder's next visit asks again
                            // (SPEC.md, "Errors seen by programs using the mount").
                            if let (SourceError::NotFound | SourceError::Changed, Some(folder)) = (&error, &folder) {
                                log::info!("{asset_id} is gone or changed on the server; its folder will be read again");
                                tree.invalidate(folder);
                            }
                            reply.error(errno_for(&error))
                        }
                        Err(_) => reply.error(Errno::EIO),
                    }
                });
            }
            // Without a known size the bytes cannot be served correctly; an empty answer would make copies silently
            // empty (principle 3).
            (_, EntryKind::File { size: None, .. }) => reply.error(Errno::EIO),
            (_, EntryKind::Folder) => reply.error(Errno::EISDIR),
        }
    }

    fn opendir(&self, _request: &Request, _inode: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        reply.opened(FileHandle(self.next_folder_handle.fetch_add(1, Ordering::Relaxed)), FopenFlags::empty());
    }

    fn releasedir(&self, _request: &Request, _inode: INodeNo, handle: FileHandle, _flags: OpenFlags, reply: ReplyEmpty) {
        self.listings.lock().expect("listings lock").remove(&handle.0);
        reply.ok();
    }

    fn readdir(&self, request: &Request, inode: INodeNo, handle: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        // Later pages come from the listing taken with the first.
        if offset > 0 {
            let taken = self.listings.lock().expect("listings lock").get(&handle.0).cloned();
            if let Some(listing) = taken {
                for (index, (child, file_type, name)) in listing.iter().enumerate().skip(offset as usize) {
                    if reply.add(INodeNo(*child), (index + 1) as u64, *file_type, name) {
                        break;
                    }
                }
                return reply.ok();
            }
        }
        let Some(record) = self.inodes.lock().expect("inode table lock").record(inode.0) else {
            return reply.error(Errno::ENOENT);
        };
        let MountNode::Tree(key) = record.node else {
            return reply.error(Errno::ENOTDIR);
        };
        let tree = self.tree.clone();
        let inodes = self.inodes.clone();
        let folder_path = record.path.clone();
        let staged = self.uploads.as_ref().map(|uploads| uploads.staging.in_folder(&key)).unwrap_or_default();
        let staged_folders = self.uploads.as_ref().map(|uploads| uploads.staging.folders_in(&key)).unwrap_or_default();
        let listings = self.listings.clone();
        // Only the first page of a listing seeds, never a search crawl's, and a count only ahead (`RecentListings`).
        let seeding = match &self.thumbnails {
            Some(thumbnails) if offset == 0 => {
                if caller::is_search_crawl(request.pid()) {
                    log::debug!("not seeding {} for a search crawl", folder_path.display());
                    None
                } else {
                    let folders: Vec<PathBuf> = thumbnails.mount_points.iter().map(|root| root.join(&folder_path)).collect();
                    Some((thumbnails.seeder.clone(), folders, self.recent_listings.is_count(&folder_path), self.counted.clone()))
                }
            }
            _ => None,
        };
        let patience = self.listing_patience.clone();
        let recent_listings = self.recent_listings.clone();
        self.spawn(async move {
            let started = std::time::Instant::now();
            // Listing and seeding share the request: under a kernel limit each gets half of it.
            let entries: Vec<Entry> = match list_detached(tree, key.clone(), within(LISTING_DEADLINE, 2), &patience).await {
                Ok(Ok(entries)) => entries,
                Ok(Err(error)) => return reply.error(errno_for(&error)),
                Err(_) => return reply.error(Errno::EIO),
            };
            let listed = started.elapsed();
            recent_listings.ended(&folder_path, seeding.as_ref().is_some_and(|(_, _, count, _)| *count));
            let mut seeded = "nothing to seed".to_string();
            if let Some((seeder, folders, count, counted)) = seeding {
                // Each path is an Appearance to the seeder: one server thumbnail, a seed for each.
                let files: Vec<SeedFile> = folders
                    .iter()
                    .flat_map(|folder| {
                        entries.iter().filter_map(move |entry| match &entry.kind {
                            EntryKind::File { asset_id, modified, .. } => {
                                Some(SeedFile { path: folder.join(&entry.name), asset_id: asset_id.clone(), modified: *modified })
                            }
                            EntryKind::Folder => None,
                        })
                    })
                    .collect();
                if count {
                    seeded = format!("a count: {} thumbnail paths to seed ahead", files.len());
                    seeder.seed_ahead(files.clone());
                    counted.counted(key.clone(), files);
                } else if !files.is_empty() {
                    let paths = files.len();
                    let seeding = seeder.seed(files);
                    let (finished, mut done) = tokio::sync::watch::channel(false);
                    tokio::spawn(async move {
                        let _ = seeding.await;
                        let _ = finished.send(true);
                    });
                    counted.visited(&key, done.clone());
                    // Past the budget the listing answers anyway; the seeding task carries on.
                    let _ = tokio::time::timeout(within(SEEDING_BUDGET, 2), done.wait_for(|finished| *finished)).await;
                    seeded = format!("{paths} thumbnail paths seeded in {} ms", (started.elapsed() - listed).as_millis());
                }
            }
            let took = started.elapsed();
            let report = format!("{} opened in {} ms: {} entries listed in {} ms, {seeded}", folder_path.display(), took.as_millis(), entries.len(), listed.as_millis());
            if took >= SLOW_FOLDER {
                log::info!("{report}");
            } else {
                log::debug!("{report}");
            }
            let mut listing: Listing = vec![
                (inode.0, FileType::Directory, ".".to_string()),
                (inode.0, FileType::Directory, "..".to_string()),
            ];
            {
                let mut table = inodes.lock().expect("inode table lock");
                if key == NodeKey::Root {
                    for name in VIRTUAL_FILES {
                        let child = table.assign(MountNode::Virtual(name), EntryKind::Folder, folder_path.join(name), false);
                        listing.push((child, FileType::RegularFile, name.to_string()));
                    }
                }
                for entry in entries {
                    let file_type = if matches!(entry.kind, EntryKind::Folder) { FileType::Directory } else { FileType::RegularFile };
                    let child = table.assign(MountNode::Tree(entry.node), entry.kind, folder_path.join(&entry.name), false);
                    listing.push((child, file_type, entry.name));
                }
                for (name, folder, _) in staged_folders {
                    let child = table.assign(MountNode::Tree(folder), EntryKind::Folder, folder_path.join(&name), false);
                    listing.push((child, FileType::Directory, name));
                }
                let listed: HashSet<String> = listing.iter().map(|(_, _, name)| name.clone()).collect();
                for (id, file) in staged.into_iter().filter(|(_, file)| !listed.contains(&file.name)) {
                    let child = table.assign(MountNode::Staged(id), staged_kind(&file), folder_path.join(&file.name), false);
                    listing.push((child, FileType::RegularFile, file.name));
                }
            }
            let listing = Arc::new(listing);
            listings.lock().expect("listings lock").insert(handle.0, listing.clone());
            for (index, (child, file_type, name)) in listing.iter().enumerate().skip(offset as usize) {
                if reply.add(INodeNo(*child), (index + 1) as u64, *file_type, name) {
                    break;
                }
            }
            reply.ok();
        });
    }

    /// `close()` waits for this, so the upload runs here: success only once the server has the file (principle 6).
    /// A reader's close does nothing, a close during an upload waits for it, and a close after a failed one fails.
    fn flush(&self, request: &Request, inode: INodeNo, handle: FileHandle, _lock_owner: LockOwner, reply: ReplyEmpty) {
        let record = self.inodes.lock().expect("inode table lock").record(inode.0);
        let (Some(InodeRecord { node: MountNode::Staged(_), .. }), Some(uploads)) = (record, &self.uploads) else {
            return reply.ok();
        };
        match uploads.staging.close(handle.0) {
            CloseAction::Done => reply.ok(),
            CloseAction::Fail(errno) => reply.error(Errno::from_i32(errno)),
            CloseAction::Wait(receiver) => self.spawn(async move {
                match wait_for(receiver).await {
                    Ok(()) => reply.ok(),
                    Err(errno) => reply.error(Errno::from_i32(errno)),
                }
            }),
            CloseAction::Upload(pending) if caller::was_killed(request.pid()) => {
                // Killed mid-copy (Ctrl+C): the bytes are partial, so they are not uploaded.
                log::warn!("not uploading {}: its writer was killed", pending.name);
                uploads.staging.finish_upload(pending, Err(libc::EIO));
                reply.error(Errno::EIO);
            }
            CloseAction::Upload(pending) => {
                let (target, staging, tree, folders) = (uploads.target.clone(), uploads.staging.clone(), self.tree.clone(), uploads.folders.clone());
                self.spawn(async move {
                    match run_upload(target, staging, tree, folders, pending).await {
                        Ok(()) => reply.ok(),
                        Err(errno) => reply.error(Errno::from_i32(errno)),
                    }
                });
            }
        }
    }

    fn release(
        &self,
        _request: &Request,
        inode: INodeNo,
        handle: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        if handle.0 == LIBRARY_FILE_HANDLE {
            // Each such handle came from one counted open, and the kernel releases each open once.
            self.open_files.fetch_sub(1, Ordering::Relaxed);
            return reply.ok();
        }
        let record = self.inodes.lock().expect("inode table lock").record(inode.0);
        if let (Some(InodeRecord { node: MountNode::Staged(id), .. }), Some(uploads)) = (record, &self.uploads) {
            uploads.staging.release(handle.0);
            // A file an extension swallows goes once its writer is done: it was never meant for the library.
            if let Some(file) = uploads.staging.get(id) {
                if !file.has_open_writer() && self.extension_at(&file.folder).is_some_and(|(extension, _)| extension.swallows(&file.name)) {
                    let _ = uploads.staging.remove(id);
                }
            }
        }
        reply.ok();
    }

    fn create(&self, _request: &Request, parent: INodeNo, name: &OsStr, _mode: u32, _umask: u32, _flags: i32, reply: ReplyCreate) {
        let (folder, folder_path) = match self.parent_folder(parent) {
            Ok(found) => found,
            Err(errno) => return reply.error(errno),
        };
        let Some(uploads) = self.uploads.as_ref().filter(|_| self.takes_files(&folder)) else {
            return reply.error(Errno::EROFS);
        };
        let Some(name) = name.to_str().map(str::to_owned) else {
            return reply.error(Errno::EINVAL);
        };
        // A file an extension swallows is staged as if under a temporary name, so it is never uploaded.
        let swallowed = self.extension_at(&folder).is_some_and(|(extension, _)| extension.swallows(&name));
        let admission = if swallowed { Admission::Staged } else { uploads.media.admission(&name) };
        if admission == Admission::Refused {
            // Refused before a byte is copied: not an image or video Immich takes (SPEC.md, "Uploads").
            note_folder(&uploads.folders, &folder, FolderUploads::not_uploaded);
            let name = name.clone();
            self.spawn(async move {
                crate::notify::notify_once_in_a_while("refused", &tr("Not uploaded: {name}").replace("{name}", &name), tr("Immich takes photos and videos only.")).await;
            });
            return reply.error(Errno::ENOTSUP);
        }
        if uploads.staging.find_folder(&folder, &name).is_some() {
            return reply.error(Errno::EEXIST);
        }
        note_folder(&uploads.folders, &folder, FolderUploads::touched);
        let (staging, tree, inodes, filesystem) = (uploads.staging.clone(), self.tree.clone(), self.inodes.clone(), self.snapshot());
        let patience = self.listing_patience.clone();
        // An extension may take a file of a picture's name as a new version of it (saving over).
        let replacer = self.extension_at(&folder).filter(|(extension, path)| extension.replaces(path));
        self.spawn(async move {
            // A name an Asset already has in this folder is taken, unless the extension takes it as a new version.
            match list_detached(tree, folder.clone(), within(LISTING_DEADLINE, 1), &patience).await {
                Ok(Ok(entries)) if replacer.is_none() && entries.iter().any(|entry| entry.name == name) => return reply.error(Errno::EEXIST),
                Ok(Ok(entries)) => note_replaced(replacer.as_ref(), &entries, &name),
                Ok(Err(error)) => return reply.error(errno_for(&error)),
                Err(_) => return reply.error(Errno::EIO),
            }
            let (id, handle) = match staging.create(&folder, &name, admission == Admission::Staged) {
                Ok(created) => created,
                Err(error) => {
                    log::warn!("could not stage {name}: {error}");
                    return reply.error(Errno::EIO);
                }
            };
            let Some(file) = staging.get(id) else { return reply.error(Errno::EIO) };
            let node = MountNode::Staged(id);
            let kind = staged_kind(&file);
            let inode = inodes.lock().expect("inode table lock").assign(node.clone(), kind.clone(), folder_path.join(&name), true);
            reply.created(&Duration::ZERO, &filesystem.attributes(inode, &node, &kind), filesystem.generation, FileHandle(handle), FopenFlags::empty());
        });
    }

    fn write(
        &self,
        _request: &Request,
        inode: INodeNo,
        handle: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let record = self.inodes.lock().expect("inode table lock").record(inode.0);
        let (Some(InodeRecord { node: MountNode::Staged(_), .. }), Some(uploads)) = (record, &self.uploads) else {
            return reply.error(Errno::EROFS);
        };
        match uploads.staging.write(handle.0, offset, data) {
            Ok(written) => reply.written(written as u32),
            Err(errno) => reply.error(Errno::from_i32(errno)),
        }
    }

    fn setattr(
        &self,
        _request: &Request,
        inode: INodeNo,
        _mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        handle: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<BsdFileFlags>,
        reply: ReplyAttr,
    ) {
        let record = self.inodes.lock().expect("inode table lock").record(inode.0);
        match (record, &self.uploads) {
            (Some(InodeRecord { node: MountNode::Staged(id), .. }), Some(uploads)) => {
                let modified = mtime.map(|time| match time {
                    TimeOrNow::SpecificTime(time) => time,
                    TimeOrNow::Now => SystemTime::now(),
                });
                // Mode and owner changes (`cp -p`) are accepted and ignored: staged files are always the user's.
                match uploads.staging.set_attributes(id, handle.map(|handle| handle.0), size, modified) {
                    Ok(()) => match uploads.staging.get(id) {
                        Some(file) => reply.attr(&Duration::ZERO, &self.staged_attributes(inode.0, id, &file)),
                        None => reply.error(Errno::ENOENT),
                    },
                    Err(errno) => reply.error(Errno::from_i32(errno)),
                }
            }
            (Some(InodeRecord { node: MountNode::Tree(NodeKey::Asset { parent, .. }), .. }), _) => reply.error(self.refusal(&parent)),
            // A copied folder's times and modes (`cp -a`, GIO's copy) are accepted and ignored, as a staged file's are:
            // the folder goes once its files have.
            (Some(InodeRecord { node: node @ MountNode::Tree(NodeKey::UploadFolder(_)), kind, .. }), Some(_)) => {
                reply.attr(&Duration::ZERO, &self.attributes(inode.0, &node, &kind))
            }
            (Some(InodeRecord { node: MountNode::Tree(key), .. }), _) => reply.error(self.refusal(&key)),
            (Some(_), _) => reply.error(Errno::EROFS),
            (None, _) => reply.error(Errno::ENOENT),
        }
    }

    /// Only a staged file can be renamed, never an Asset (principle 4), and never onto an Asset's name. A temporary
    /// name made real uploads at the writer's close if it is still open (GIO renames before closing), so the folder
    /// is never locked for an upload; a file already closed (rsync) uploads here, and this rename reports the result.
    fn rename(&self, _request: &Request, parent: INodeNo, name: &OsStr, new_parent: INodeNo, new_name: &OsStr, flags: RenameFlags, reply: ReplyEmpty) {
        let ((folder, _), (new_folder, new_folder_path)) = match (self.parent_folder(parent), self.parent_folder(new_parent)) {
            (Ok(from), Ok(to)) => (from, to),
            (Err(errno), _) | (_, Err(errno)) => return reply.error(errno),
        };
        let (Some(name), Some(new_name)) = (name.to_str(), new_name.to_str().map(str::to_owned)) else {
            return reply.error(Errno::EINVAL);
        };
        let Some(uploads) = &self.uploads else { return reply.error(Errno::EROFS) };
        let Some((id, file)) = uploads.staging.find(&folder, name) else {
            // A picture or folder of an extension, moved within it: the extension moves it (changes its tags).
            if let (Some((extension, from)), Some((_, to))) = (self.extension_at(&folder), self.extension_at(&new_folder)) {
                if flags.contains(RenameFlags::RENAME_EXCHANGE) || flags.contains(RenameFlags::RENAME_WHITEOUT) {
                    return reply.error(Errno::EINVAL);
                }
                let (tree, patience, name) = (self.tree.clone(), self.listing_patience.clone(), name.to_owned());
                return self.spawn(async move {
                    let entry = match entry_named(tree.clone(), folder.clone(), &name, &patience).await {
                        Ok(entry) => entry,
                        Err(errno) => return reply.error(errno),
                    };
                    let moved = match (&entry.kind, &entry.node) {
                        // A new name is the picture's real name: the extension renames it for real (after the move, if
                        // the folder changes too).
                        (EntryKind::File { asset_id, .. }, _) if name != new_name => {
                            let moved = if from == to { Ok(()) } else { extension.move_file(&from, asset_id, &to).await };
                            match moved {
                                Ok(()) => extension.rename_file(&to, asset_id, &new_name).await,
                                Err(error) => Err(error),
                            }
                        }
                        (EntryKind::File { asset_id, .. }, _) => extension.move_file(&from, asset_id, &to).await,
                        (EntryKind::Folder, NodeKey::Extension(child)) => extension.move_folder(child, &to, &new_name).await,
                        _ => return reply.error(Errno::EPERM),
                    };
                    match moved {
                        Ok(()) => {
                            forget_extension(&tree);
                            reply.ok()
                        }
                        Err(error) => reply.error(refused(&format!("moving {name:?} to {new_name:?}"), &error)),
                    }
                });
            }
            return reply.error(self.refusal(&folder));
        };
        if file.is_receipt() {
            return reply.error(Errno::EPERM);
        }
        if flags.contains(RenameFlags::RENAME_EXCHANGE) || flags.contains(RenameFlags::RENAME_WHITEOUT) {
            return reply.error(Errno::EINVAL);
        }
        if !self.takes_files(&new_folder) {
            return reply.error(Errno::EROFS);
        }
        let admission = uploads.media.admission(&new_name);
        if admission == Admission::Refused {
            return reply.error(Errno::ENOTSUP);
        }
        if flags.contains(RenameFlags::RENAME_NOREPLACE) && uploads.staging.find(&new_folder, &new_name).is_some() {
            return reply.error(Errno::EEXIST);
        }
        // A copied folder's name is taken: a file of that name would hide the folder.
        if uploads.staging.find_folder(&new_folder, &new_name).is_some() {
            return reply.error(Errno::EEXIST);
        }
        let (target, staging, tree, inodes) = (uploads.target.clone(), uploads.staging.clone(), self.tree.clone(), self.inodes.clone());
        let folders = uploads.folders.clone();
        let patience = self.listing_patience.clone();
        // An extension may take a staged file renamed onto a picture's name as a new version of it (an editor saving to
        // a temporary file, then renaming it over the original).
        let replacer = self.extension_at(&new_folder).filter(|(extension, path)| extension.replaces(path));
        self.spawn(async move {
            // An Asset's name in the target folder is taken (principle 8), unless the extension takes new versions.
            match list_detached(tree.clone(), new_folder.clone(), within(LISTING_DEADLINE, 1), &patience).await {
                Ok(Ok(entries)) if replacer.is_none() && entries.iter().any(|entry| entry.name == new_name) => return reply.error(Errno::EEXIST),
                Ok(Ok(entries)) => note_replaced(replacer.as_ref(), &entries, &new_name),
                Ok(Err(error)) => return reply.error(errno_for(&error)),
                Err(_) => return reply.error(Errno::EIO),
            }
            if let Err(errno) = staging.rename(id, &new_folder, &new_name, admission == Admission::Staged) {
                return reply.error(Errno::from_i32(errno));
            }
            inodes.lock().expect("inode table lock").assign(MountNode::Staged(id), staged_kind(&file), new_folder_path.join(&new_name), false);
            match staging.upload_after_rename(id) {
                None => reply.ok(),
                Some(pending) => match run_upload(target, staging, tree, folders, pending).await {
                    Ok(()) => reply.ok(),
                    Err(errno) => reply.error(Errno::from_i32(errno)),
                },
            }
        });
    }

    /// Removing a file in Upload is allowed (a cancelled copy cleaning up, a receipt going early); an Asset cannot be
    /// removed, since that would change the library itself (principles 4, 5).
    fn unlink(&self, _request: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let (folder, _) = match self.parent_folder(parent) {
            Ok(found) => found,
            Err(errno) => return reply.error(errno),
        };
        let staged = name.to_str().and_then(|name| self.uploads.as_ref().and_then(|uploads| uploads.staging.find(&folder, name)));
        match (staged, &self.uploads) {
            (Some((id, _)), Some(uploads)) => match uploads.staging.remove(id) {
                Ok(()) => reply.ok(),
                Err(errno) => reply.error(Errno::from_i32(errno)),
            },
            // A picture in an extension's folder: the extension deletes it, as its folder declares.
            (None, Some(_)) if self.extension_at(&folder).is_some() => {
                let (Some((extension, path)), Some(name)) = (self.extension_at(&folder), name.to_str().map(str::to_owned)) else {
                    return reply.error(Errno::ENOENT);
                };
                let (tree, patience) = (self.tree.clone(), self.listing_patience.clone());
                self.spawn(async move {
                    let entry = match entry_named(tree.clone(), folder.clone(), &name, &patience).await {
                        Ok(entry) => entry,
                        Err(errno) => return reply.error(errno),
                    };
                    let EntryKind::File { asset_id, .. } = entry.kind else { return reply.error(Errno::EISDIR) };
                    match extension.remove(&path, &asset_id).await {
                        Ok(()) => {
                            tree.invalidate(&folder);
                            reply.ok()
                        }
                        Err(error) => reply.error(refused(&format!("deleting {name:?}"), &error)),
                    }
                });
            }
            _ => reply.error(self.refusal(&folder)),
        }
    }

    /// Whether the caller may read, write or search here, which file managers ask before they offer a change (GNOME
    /// Files draws its read-only emblem from it). Only Photos' folders, with uploads, and the files being copied in
    /// may be written; the modes would say yes everywhere, since they are what copies get.
    fn access(&self, _request: &Request, inode: INodeNo, mask: AccessFlags, reply: ReplyEmpty) {
        let Some(record) = self.inodes.lock().expect("inode table lock").record(inode.0) else { return reply.error(Errno::ENOENT) };
        let writable = match (&record.node, &record.kind) {
            (MountNode::Staged(_), _) => true,
            (MountNode::Tree(key), EntryKind::Folder) => self.takes_files(key),
            _ => false,
        };
        let searchable = matches!(record.kind, EntryKind::Folder);
        let allowed = !((mask.contains(AccessFlags::W_OK) && !writable) || (mask.contains(AccessFlags::X_OK) && !searchable));
        // A file of a folder taken for a count, being shown after all: its seeds first (`Counted`).
        if let (MountNode::Tree(NodeKey::Asset { parent, .. }), Some(thumbnails)) = (&record.node, &self.thumbnails) {
            if self.counted.holds(parent) {
                let (counted, seeder, folder) = (self.counted.clone(), thumbnails.seeder.clone(), (**parent).clone());
                return self.spawn(async move {
                    if let Some(mut done) = counted.promote(&folder, &seeder) {
                        let _ = tokio::time::timeout(within(SEEDING_BUDGET, 1), done.wait_for(|finished| *finished)).await;
                    }
                    if allowed { reply.ok() } else { reply.error(Errno::EACCES) }
                });
            }
        }
        if allowed { reply.ok() } else { reply.error(Errno::EACCES) }
    }

    /// No ioctls: KIO asks for the filesystem's label (`FS_IOC_GETFSLABEL`) when it copies, and takes no for an answer.
    #[allow(clippy::too_many_arguments)]
    fn ioctl(
        &self,
        _request: &Request,
        _inode: INodeNo,
        _handle: FileHandle,
        _flags: IoctlFlags,
        _command: u32,
        _input: &[u8],
        _output_size: u32,
        reply: ReplyIoctl,
    ) {
        reply.error(Errno::ENOTTY);
    }

    fn mknod(&self, _request: &Request, parent: INodeNo, _name: &OsStr, _mode: u32, _umask: u32, _rdev: u32, reply: ReplyEntry) {
        match self.parent_folder(parent) {
            Ok((folder, _)) => reply.error(self.refusal(&folder)),
            Err(errno) => reply.error(errno),
        }
    }

    fn symlink(&self, _request: &Request, parent: INodeNo, _link_name: &OsStr, _target: &Path, reply: ReplyEntry) {
        match self.parent_folder(parent) {
            Ok((folder, _)) => reply.error(self.refusal(&folder)),
            Err(errno) => reply.error(errno),
        }
    }

    fn link(&self, _request: &Request, _inode: INodeNo, new_parent: INodeNo, _new_name: &OsStr, reply: ReplyEntry) {
        match self.parent_folder(new_parent) {
            Ok((folder, _)) => reply.error(self.refusal(&folder)),
            Err(errno) => reply.error(errno),
        }
    }

    /// A folder copied into Upload, or into a folder copied there: its photos and videos upload as they arrive, and
    /// its albums follow once the copy has settled (`crate::folders`). A hidden folder (a thumbnail cache, a version
    /// control folder) is refused, as hidden files are; everywhere else the mount is a view.
    fn mkdir(&self, _request: &Request, parent: INodeNo, name: &OsStr, _mode: u32, _umask: u32, reply: ReplyEntry) {
        let (folder, folder_path) = match self.parent_folder(parent) {
            Ok(found) => found,
            Err(errno) => return reply.error(errno),
        };
        // In an extension's folders, the extension makes it (an album, for the tag tree).
        if let (Some((extension, path)), Some(_)) = (self.extension_at(&folder), &self.uploads) {
            let Some(name) = name.to_str() else { return reply.error(Errno::EINVAL) };
            return match extension.make_folder(&path, name) {
                Ok(part) => {
                    self.tree.invalidate(&folder);
                    let node = MountNode::Tree(NodeKey::Extension([path, vec![part]].concat()));
                    let inode = self.inodes.lock().expect("inode table lock").assign(node.clone(), EntryKind::Folder, folder_path.join(name), true);
                    reply.entry(&Duration::ZERO, &self.attributes(inode, &node, &EntryKind::Folder), self.generation)
                }
                Err(error) => reply.error(refused(&format!("making the folder {name:?}"), &error)),
            };
        }
        let Some(uploads) = self.uploads.as_ref().filter(|_| is_upload_folder(&folder)) else {
            return reply.error(self.refusal(&folder));
        };
        let Some(name) = name.to_str() else { return reply.error(Errno::EINVAL) };
        if name.starts_with('.') {
            return reply.error(Errno::EPERM);
        }
        match uploads.staging.create_folder(&folder, name) {
            Ok(key) => {
                note_folder(&uploads.folders, &key, FolderUploads::folder_created);
                let node = MountNode::Tree(key);
                let inode = self.inodes.lock().expect("inode table lock").assign(node.clone(), EntryKind::Folder, folder_path.join(name), true);
                reply.entry(&Duration::ZERO, &self.attributes(inode, &node, &EntryKind::Folder), self.generation)
            }
            Err(errno) => reply.error(Errno::from_i32(errno)),
        }
    }

    /// An empty folder copied into Upload may be removed (a cancelled copy cleaning up); the library's folders may not.
    fn rmdir(&self, _request: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let folder = match self.parent_folder(parent) {
            Ok((folder, _)) => folder,
            Err(errno) => return reply.error(errno),
        };
        let found = name.to_str().and_then(|name| self.uploads.as_ref().and_then(|uploads| Some((uploads, uploads.staging.find_folder(&folder, name)?))));
        match found {
            Some((uploads, key)) => match uploads.staging.remove_folder(&key) {
                Ok(()) => {
                    note_folder(&uploads.folders, &key, |folders, path, _| folders.folder_removed(path));
                    reply.ok()
                }
                Err(errno) => reply.error(Errno::from_i32(errno)),
            },
            // A folder of an extension: the extension takes it away, whatever it holds (the kernel leaves that to us).
            None if self.uploads.is_some() && self.extension_at(&folder).is_some() => {
                let (Some((extension, _)), Some(name)) = (self.extension_at(&folder), name.to_str().map(str::to_owned)) else {
                    return reply.error(Errno::ENOENT);
                };
                let (tree, patience) = (self.tree.clone(), self.listing_patience.clone());
                self.spawn(async move {
                    let child = match entry_named(tree.clone(), folder, &name, &patience).await {
                        Ok(Entry { node: NodeKey::Extension(child), kind: EntryKind::Folder, .. }) => child,
                        Ok(_) => return reply.error(Errno::ENOTDIR),
                        Err(errno) => return reply.error(errno),
                    };
                    match extension.remove_folder(&child).await {
                        Ok(()) => {
                            forget_extension(&tree);
                            reply.ok()
                        }
                        Err(error) => reply.error(refused(&format!("deleting the folder {name:?}"), &error)),
                    }
                });
            }
            None => reply.error(self.refusal(&folder)),
        }
    }

    // The next two tell the kernel once that the mount has no extended attributes, so it stops asking. fuser's
    // defaults answer the same, but log a warning each time.
    fn getxattr(&self, _request: &Request, _inode: INodeNo, _name: &OsStr, _size: u32, reply: ReplyXattr) {
        reply.error(Errno::ENOSYS);
    }

    fn listxattr(&self, _request: &Request, _inode: INodeNo, _size: u32, reply: ReplyXattr) {
        reply.error(Errno::ENOSYS);
    }

    /// With uploads on, the staging filesystem's free space, so a file manager's space check before a copy is
    /// meaningful (ARCHITECTURE.md, "Uploads").
    fn statfs(&self, _request: &Request, _inode: INodeNo, reply: ReplyStatfs) {
        if let Some(space) = self.uploads.as_ref().and_then(|uploads| free_space(uploads.staging.directory())) {
            return reply.statfs(space.blocks, space.free, space.available, 0, 0, space.block_size, 255, space.block_size);
        }
        reply.statfs(1 << 28, 0, 0, 0, 0, 4096, 255, 4096);
    }
}

pub(crate) struct FreeSpace {
    pub(crate) blocks: u64,
    free: u64,
    pub(crate) available: u64,
    pub(crate) block_size: u32,
}

pub(crate) fn free_space(directory: &Path) -> Option<FreeSpace> {
    let path = std::ffi::CString::new(directory.as_os_str().as_encoded_bytes()).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stats) } != 0 {
        return None;
    }
    Some(FreeSpace {
        blocks: stats.f_blocks as u64,
        free: stats.f_bfree as u64,
        available: stats.f_bavail as u64,
        block_size: stats.f_frsize as u32,
    })
}

impl<Library, Names, Content> ImmichFilesystem<Library, Names, Content> {
    /// The parts of the filesystem a spawned task needs to build attributes.
    fn snapshot(&self) -> AttributeMaker {
        AttributeMaker {
            owner_uid: self.owner_uid,
            owner_gid: self.owner_gid,
            volume_info_size: self.volume_info.len() as u64,
            mounted_at: self.mounted_at,
            generation: self.generation,
        }
    }
}

/// Builds attributes inside spawned tasks, without holding the filesystem.
#[derive(Clone, Copy)]
struct AttributeMaker {
    owner_uid: u32,
    owner_gid: u32,
    volume_info_size: u64,
    mounted_at: SystemTime,
    generation: Generation,
}

impl AttributeMaker {
    fn attributes(&self, inode: u64, node: &MountNode, kind: &EntryKind) -> FileAttr {
        // The modes are what a copy of the file or folder gets, so a photo copied out is an ordinary file (0644) and
        // a copied album an ordinary folder (0755). What the mount allows is `access()`'s answer and each operation's.
        let (file_type, permissions, size, modified) = match (node, kind) {
            (MountNode::Virtual(name), _) => {
                let size = match *name {
                    VOLUME_INFO => self.volume_info_size,
                    DIRECTORY => DIRECTORY_TEXT.len() as u64,
                    _ => 0,
                };
                (FileType::RegularFile, 0o644, size, self.mounted_at)
            }
            (_, EntryKind::Folder) => (FileType::Directory, 0o755, 0, self.mounted_at),
            (_, EntryKind::File { size, modified, .. }) => (FileType::RegularFile, 0o644, size.unwrap_or(0), SystemTime::from(*modified)),
        };
        FileAttr {
            ino: INodeNo(inode),
            size,
            blocks: size.div_ceil(512),
            atime: modified,
            mtime: modified,
            ctime: modified,
            crtime: modified,
            kind: file_type,
            perm: permissions,
            nlink: if file_type == FileType::Directory { 2 } else { 1 },
            uid: self.owner_uid,
            gid: self.owner_gid,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }
}

/// Mount the filesystem at `mountpoint`, serving requests on a background thread until the returned session is
/// dropped. Without uploads the whole mount is read-only at the kernel level too.
pub fn mount<Library, Names, Content>(
    filesystem: ImmichFilesystem<Library, Names, Content>,
    mountpoint: &Path,
) -> std::io::Result<BackgroundSession>
where
    Library: LibrarySource + 'static,
    Names: NameMemory + 'static,
    Content: ContentSource + ThumbnailSource + UploadTarget + 'static,
{
    let limit = *REQUEST_LIMIT.get_or_init(kernel_request_limit);
    if let Some(limit) = limit {
        log::warn!(
            "this system limits one FUSE request to {} s (fs.fuse.default_request_timeout); uploads and reads longer than that fail, so the mount is not aborted",
            limit.as_secs()
        );
    }
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName("immich".to_string()),
        MountOption::Subtype("immich".to_string()),
        MountOption::NoSuid,
        MountOption::NoDev,
        MountOption::NoExec,
        // No `default_permissions`: the modes are what copies get (0644, 0755), so the kernel would allow every
        // change; the daemon refuses each one itself, and answers `access()`. Only the mounting user reaches the
        // mount either way (no `allow_other`).
    ];
    if filesystem.uploads.is_none() {
        config.mount_options.push(MountOption::RO);
    }
    fuser::spawn_mount(filesystem, mountpoint, &config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_prefetched_once_three_of_its_files_are_peeked() {
        let watch = PeekWatch::default();
        let folder = NodeKey::Root;
        assert!(!watch.note(&folder, "a"));
        assert!(!watch.note(&folder, "a"), "one file peeked again is no series");
        assert!(!watch.note(&folder, "b"));
        assert!(watch.note(&folder, "c"));
        assert!(!watch.note(&folder, "d"), "a folder is prefetched once");
    }

    #[test]
    fn a_subfolder_listed_right_after_its_parent_is_a_count() {
        let recent = RecentListings::default();
        assert!(!recent.is_count(Path::new("Photos/2024")), "its parent was not listed");
        recent.ended(Path::new("Photos/2024"), false);
        assert!(!recent.is_count(Path::new("Photos/2024/01 January")), "no sibling listed: one subfolder opened");
        recent.ended(Path::new("Photos/2024/01 January"), false);
        assert!(recent.is_count(Path::new("Photos/2024/03 March")), "a counter lists them one after another");
        recent.ended(Path::new("Photos/2024/03 March"), true);
        assert!(recent.is_count(Path::new("Photos/2024/04 April")));
        assert!(!recent.is_count(Path::new("Photos/2024/03 March")), "listed again at once: opened");
        assert!(!recent.is_count(Path::new("")), "the root has no parent");
    }

    #[test]
    fn only_names_that_never_name_an_asset_are_remembered_as_absent() {
        for probe in [".directory", ".hidden", ".Trash-1000", "autorun.inf", "desktop.ini", "Thumbs.db", "title.tik", "code"] {
            assert!(is_probe_name(probe), "{probe}");
        }
        for asset in ["2024-03-15 14.32.07.jpg", "IMG_1234.JPG", "2023 - Summer trip", ".Private", ".hidden photo.jpg"] {
            assert!(!is_probe_name(asset), "{asset}");
        }
    }
}
