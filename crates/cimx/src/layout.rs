//! The layout engine: from the pictures' tags, the albums and the declaration to the folder tree, and the faults in
//! the tags that keep a picture or an album out of it.
//!
//! The rules:
//! - A top folder holds the pictures carrying its tag. Each level below it is one kind of tag: a picture goes into the
//!   folder of each value of that kind it carries, and stays at the level where its tags end.
//! - Every declared value shows as a folder, even when empty.
//! - A picture whose tags skip a level (a year but no device, where the device comes first): with `gaps = "strict"`
//!   it is not placed in that top folder (the tags are at fault, and the hunt lists it); with `gaps = "skip"` the level
//!   is passed over and it shows under the next level it has. With `skip`, a folder lists the values of every later
//!   level, and a folder stands for its tags and none of the kinds it passed over.
//! - An album shows as a subfolder of the deepest folder whose tags all its tagged pictures carry, in every top folder
//!   whose tag they all carry. Pictures without any top folder's tag do not count for that, and show inside the album
//!   only. Inside the album are all its pictures; outside it, in that top folder, they do not show.
//! - An album whose tagged pictures share no top folder stretches over several paths: it shows nowhere.
//! - A declared tag folder keeps its name; an album of the same name in that folder gets a counter.
//! - A stack shows as one folder where its lead would show (in an album folder too), named after the lead's file name
//!   without its number and extension; inside are its members shown in that folder, the lead first. They do not show
//!   beside it. Where the lead is not shown (in the trash, say), the first member shown takes its place.
//!
//! Folders are keyed by parts: `f:<top folder>`, `t:<tag>`, `a:<album id>` and `s:<stack id>`, from the root down. A
//! stack folder and an album folder are told apart by their key, never by their name.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Utc};
use immich_mount_core::model::Asset;
use immich_mount_core::tree::ExtensionFolder;
use serde::Serialize;

use crate::declaration::{Declaration, GapMode, TopFolder};

/// A picture and the values of every tag of the user's on it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Picture {
    pub asset: Asset,
    /// The camera that made it (make and model), when its metadata says.
    pub camera: Option<String>,
    pub tags: BTreeSet<String>,
}

/// An album, with the ids of its pictures.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AlbumInfo {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    /// The owner's email, when another user owns it; `None` for the user's own album.
    pub foreign_owner: Option<String>,
    pub asset_ids: Vec<String>,
}

/// A stack, with the ids of its members in the Gallery's order, the lead first, and the lead's file name (kept also
/// while the lead itself is not shown).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StackInfo {
    pub id: String,
    pub lead: String,
    pub lead_name: String,
    pub members: Vec<String>,
}

/// What the layout is made from.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Library {
    /// By Asset id.
    pub pictures: BTreeMap<String, Picture>,
    pub albums: Vec<AlbumInfo>,
    /// The user's tags as Immich has them, by id and value.
    pub tags: Vec<(String, String)>,
    /// The stacks (a library kept before stacks were read has none).
    #[serde(default)]
    pub stacks: Vec<StackInfo>,
}

/// One folder of the tree: subfolders, and the ids of the pictures in it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Listing {
    pub folders: Vec<ExtensionFolder>,
    pub assets: Vec<String>,
}

/// A fault the hunt reports.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "fault", rename_all = "kebab-case")]
pub enum Finding {
    /// No top folder's tag: the picture shows in no top folder.
    Untagged { asset_id: String, file_name: String },
    /// No top folder's tag, and the classifier was asked but is not sure enough: the best category and its
    /// probability in percent. Never guessed; a person decides, or a better question does.
    NeedsClassifier { asset_id: String, file_name: String, best: String, percent: u32 },
    /// Received, no place decided: the classifier's category is a folder of our own pictures only (`photos`), which a
    /// received picture never enters.
    ReceivedNoPlace { asset_id: String, file_name: String, best: String },
    /// A level is skipped: the picture is not placed in this top folder.
    Gap { asset_id: String, file_name: String, folder: String, missing: String },
    /// In a top folder declared `complete`, a level it has no value of (and the keeper could not read from it).
    Incomplete { asset_id: String, file_name: String, folder: String, missing: String },
    /// A tag the declaration does not name.
    UndeclaredTag { asset_id: String, file_name: String, tag: String },
    /// A level's tag that no top folder of the picture has a level for, so no folder shows it.
    UnshownTag { asset_id: String, file_name: String, tag: String },
    /// An album whose tagged pictures share no top folder.
    AlbumStretches { album_id: String, name: String, folders: Vec<String> },
    /// An album with no tagged picture, so nothing places it.
    AlbumUnplaced { album_id: String, name: String },
    /// An album named as a tag folder beside it.
    AlbumClash { album_id: String, name: String, path: String },
    /// An album another user owns.
    AlbumShared { album_id: String, name: String, owner: String },
}

/// The tree and the faults.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    /// By the key parts from the root down; the root is the empty path.
    pub listings: HashMap<Vec<String>, Listing>,
    pub findings: Vec<Finding>,
}

impl Layout {
    /// Every folder path that holds the picture. A picture in a stack folder shows where the stack folder is.
    pub fn paths_of(&self, asset_id: &str) -> Vec<Vec<String>> {
        let mut paths: Vec<Vec<String>> = self
            .listings
            .iter()
            .filter(|(_, listing)| listing.assets.iter().any(|id| id == asset_id))
            .map(|(path, _)| if is_stack_path(path) { path[..path.len() - 1].to_vec() } else { path.clone() })
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }
}

pub fn top_key(folder: &TopFolder) -> String {
    format!("f:{}", folder.name)
}

pub fn tag_key(tag: &str) -> String {
    format!("t:{tag}")
}

pub fn album_key(album_id: &str) -> String {
    format!("a:{album_id}")
}

pub fn stack_key(stack_id: &str) -> String {
    format!("s:{stack_id}")
}

/// Whether the folder at `path` is a stack folder.
pub fn is_stack_path(path: &[String]) -> bool {
    path.last().is_some_and(|part| part.starts_with("s:"))
}

/// The name of a stack's folder: its lead's file name without the extension and without the lead's number (`_1`).
pub fn stack_folder_name(lead_name: &str) -> String {
    let stem = match lead_name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => lead_name,
    };
    match stem.strip_suffix("_1") {
        Some(base) if !base.is_empty() => base.to_owned(),
        _ => stem.to_owned(),
    }
}

fn reserved(key: String, name: &str) -> ExtensionFolder {
    ExtensionFolder { key, name: name.to_owned(), reserved: true, created_at: DateTime::<Utc>::UNIX_EPOCH }
}

/// The tree the declaration makes of the library, and the faults found on the way.
pub fn build(declaration: &Declaration, library: &Library) -> Layout {
    let mut layout = Layout::default();
    layout.listings.insert(
        Vec::new(),
        Listing { folders: declaration.folders.iter().map(|folder| reserved(top_key(folder), &folder.name)).collect(), assets: Vec::new() },
    );
    let top_tags: Vec<&str> = declaration.folders.iter().map(TopFolder::tag).collect();
    let has_top_tag = |picture: &Picture| top_tags.iter().any(|tag| picture.tags.contains(*tag));
    let mut placed_albums: HashSet<&str> = HashSet::new();

    for folder in &declaration.folders {
        let base = vec![top_key(folder)];
        skeleton(declaration, folder, None, base.clone(), &mut layout.listings);

        let mut in_albums: HashSet<&str> = HashSet::new();
        for album in library.albums.iter().filter(|album| !is_source(declaration, album)) {
            let counting: Vec<&Picture> = album.asset_ids.iter().filter_map(|id| library.pictures.get(id)).filter(|picture| has_top_tag(picture)).collect();
            if counting.is_empty() || !counting.iter().all(|picture| picture.tags.contains(folder.tag())) {
                continue;
            }
            let mut path = base.clone();
            for kind in &folder.levels {
                let values = &declaration.kinds[kind].tags;
                let common: Vec<&String> = values.iter().filter(|value| counting.iter().all(|picture| picture.tags.contains(*value))).collect();
                let none_has_it = || counting.iter().all(|picture| !values.iter().any(|value| picture.tags.contains(value)));
                match common.as_slice() {
                    [only] => path.push(tag_key(only)),
                    // With `skip`, a level none of its pictures has is passed over, as it is for each of them.
                    [] if folder.gaps == GapMode::Skip && none_has_it() => {}
                    _ => break,
                }
            }
            placed_albums.insert(&album.id);
            let parent = layout.listings.get_mut(&path).expect("an album's place is a declared folder");
            if parent.folders.iter().any(|child| child.reserved && child.name.to_lowercase() == album.name.to_lowercase()) {
                layout.findings.push(Finding::AlbumClash { album_id: album.id.clone(), name: album.name.clone(), path: shown_path(declaration, &path) });
            }
            parent.folders.push(ExtensionFolder { key: album_key(&album.id), name: album.name.clone(), reserved: false, created_at: album.created_at });
            let members: Vec<String> = album.asset_ids.iter().filter(|id| library.pictures.contains_key(*id)).cloned().collect();
            in_albums.extend(album.asset_ids.iter().map(String::as_str));
            path.push(album_key(&album.id));
            layout.listings.insert(path, Listing { folders: Vec::new(), assets: members });
        }

        for (asset_id, picture) in &library.pictures {
            if !picture.tags.contains(folder.tag()) {
                continue;
            }
            match placements(declaration, folder, picture) {
                Err(missing) => layout.findings.push(Finding::Gap {
                    asset_id: asset_id.clone(),
                    file_name: picture.asset.original_file_name.clone(),
                    folder: folder.name.clone(),
                    missing: missing.to_owned(),
                }),
                Ok(paths) if folder.complete && folder.gaps == GapMode::Strict && paths.iter().any(|path| path.len() < folder.levels.len()) => {
                    let depth = paths.iter().map(Vec::len).min().unwrap_or(0);
                    layout.findings.push(Finding::Incomplete {
                        asset_id: asset_id.clone(),
                        file_name: picture.asset.original_file_name.clone(),
                        folder: folder.name.clone(),
                        missing: folder.levels[depth].clone(),
                    });
                    if !in_albums.contains(asset_id.as_str()) {
                        for path in paths {
                            let mut full = base.clone();
                            full.extend(path);
                            layout.listings.get_mut(&full).expect("a placement is a declared folder").assets.push(asset_id.clone());
                        }
                    }
                }
                Ok(_) if in_albums.contains(asset_id.as_str()) => {}
                Ok(paths) => {
                    for path in paths {
                        let mut full = base.clone();
                        full.extend(path);
                        layout.listings.get_mut(&full).expect("a placement is a declared folder").assets.push(asset_id.clone());
                    }
                }
            }
        }
    }

    for album in library.albums.iter().filter(|album| !is_source(declaration, album)) {
        if let Some(owner) = &album.foreign_owner {
            layout.findings.push(Finding::AlbumShared { album_id: album.id.clone(), name: album.name.clone(), owner: owner.clone() });
        }
        if placed_albums.contains(album.id.as_str()) {
            continue;
        }
        let folders: BTreeSet<String> = album
            .asset_ids
            .iter()
            .filter_map(|id| library.pictures.get(id))
            .flat_map(|picture| declaration.folders.iter().filter(|folder| picture.tags.contains(folder.tag())).map(|folder| folder.name.clone()))
            .collect();
        layout.findings.push(if folders.is_empty() {
            Finding::AlbumUnplaced { album_id: album.id.clone(), name: album.name.clone() }
        } else {
            Finding::AlbumStretches { album_id: album.id.clone(), name: album.name.clone(), folders: folders.into_iter().collect() }
        });
    }

    let declared: HashSet<String> = declaration.tags().into_iter().collect();
    for (asset_id, picture) in &library.pictures {
        let file_name = || picture.asset.original_file_name.clone();
        let its_folders: Vec<&TopFolder> = declaration.folders.iter().filter(|folder| picture.tags.contains(folder.tag())).collect();
        if its_folders.is_empty() {
            layout.findings.push(Finding::Untagged { asset_id: asset_id.clone(), file_name: file_name() });
        }
        for tag in &picture.tags {
            if !declared.contains(tag) {
                layout.findings.push(Finding::UndeclaredTag { asset_id: asset_id.clone(), file_name: file_name(), tag: tag.clone() });
            } else if let Some(kind) = declaration.kind_of(tag) {
                if !its_folders.is_empty() && !its_folders.iter().any(|folder| folder.levels.iter().any(|level| level == kind)) {
                    layout.findings.push(Finding::UnshownTag { asset_id: asset_id.clone(), file_name: file_name(), tag: tag.clone() });
                }
            }
        }
    }

    for listing in layout.listings.values_mut() {
        listing.assets.sort_by(|left, right| {
            let uploaded = |id: &String| library.pictures[id].asset.uploaded_at;
            uploaded(left).cmp(&uploaded(right)).then_with(|| left.cmp(right))
        });
        listing.assets.dedup();
    }
    show_stacks(&mut layout, library);
    layout.findings.sort();
    layout
}

/// Turn each stack into one folder in every folder that shows its lead (or, with the lead not shown, its first member
/// shown), holding the members that folder shows, the lead first; they leave the folder itself. A member whose tags
/// put it elsewhere shows there, as a plain picture.
fn show_stacks(layout: &mut Layout, library: &Library) {
    for stack in &library.stacks {
        let members: Vec<String> = stack.members.iter().filter(|id| library.pictures.contains_key(*id)).cloned().collect();
        let Some(anchor) = members.first() else { continue };
        let mut places: Vec<Vec<String>> =
            layout.listings.iter().filter(|(path, listing)| !is_stack_path(path) && listing.assets.contains(anchor)).map(|(path, _)| path.clone()).collect();
        places.sort();
        for place in places {
            let listing = layout.listings.get_mut(&place).expect("found above");
            let here: Vec<String> = members.iter().filter(|id| listing.assets.contains(id)).cloned().collect();
            listing.assets.retain(|id| !here.contains(id));
            listing.folders.push(ExtensionFolder {
                key: stack_key(&stack.id),
                name: stack_folder_name(&stack.lead_name),
                reserved: false,
                created_at: library.pictures[anchor].asset.uploaded_at,
            });
            let mut inside = place;
            inside.push(stack_key(&stack.id));
            layout.listings.insert(inside, Listing { folders: Vec::new(), assets: here });
        }
    }
}

/// Whether an album is one of the declared source albums: never a folder, never a finding.
pub fn is_source(declaration: &Declaration, album: &AlbumInfo) -> bool {
    declaration.source_albums.iter().any(|source| crate::case::same(&source.album, &album.name))
}

/// The declared folders below `path`, whose deepest tag is of level `after`: every value of the next level (with
/// `skip`, of every later level), empty ones included, and their folders in turn.
fn skeleton(declaration: &Declaration, folder: &TopFolder, after: Option<usize>, path: Vec<String>, listings: &mut HashMap<Vec<String>, Listing>) {
    let children: Vec<(usize, &String)> =
        folder.next_levels(after).flat_map(|level| declaration.kinds[&folder.levels[level]].tags.iter().map(move |value| (level, value))).collect();
    listings.insert(
        path.clone(),
        Listing { folders: children.iter().map(|(_, value)| reserved(tag_key(value), declaration.shown_name(value))).collect(), assets: Vec::new() },
    );
    for (level, value) in children {
        let mut child = path.clone();
        child.push(tag_key(value));
        skeleton(declaration, folder, Some(level), child, listings);
    }
}

/// The folders below a top folder a picture goes into, as key parts. A level its tags skip is the kind returned as
/// the fault with `strict`, and passed over with `skip`.
fn placements<'a>(declaration: &Declaration, folder: &'a TopFolder, picture: &Picture) -> Result<Vec<Vec<String>>, &'a str> {
    let values: Vec<Vec<&String>> =
        folder.levels.iter().map(|kind| declaration.kinds[kind].tags.iter().filter(|value| picture.tags.contains(*value)).collect()).collect();
    let depth = values.iter().take_while(|level| !level.is_empty()).count();
    if folder.gaps == GapMode::Strict && values[depth..].iter().any(|level| !level.is_empty()) {
        return Err(&folder.levels[depth]);
    }
    let mut paths: Vec<Vec<String>> = vec![Vec::new()];
    for level in values.iter().filter(|level| !level.is_empty()) {
        paths = paths.iter().flat_map(|path| level.iter().map(move |value| [path.clone(), vec![tag_key(value)]].concat())).collect();
    }
    Ok(paths)
}

/// Tag changes to make: tags to put on and to take off pictures, by tag value, and pictures to move to the trash with
/// the tags they have.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub tag: BTreeMap<String, BTreeSet<String>>,
    pub untag: BTreeMap<String, BTreeSet<String>>,
    pub trash: BTreeSet<String>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.tag.is_empty() && self.untag.is_empty() && self.trash.is_empty()
    }

    /// The library as it is once the plan is carried out.
    pub fn applied(&self, library: &Library) -> Library {
        let mut library = library.clone();
        for (tag, ids) in &self.tag {
            for id in ids {
                if let Some(picture) = library.pictures.get_mut(id) {
                    picture.tags.insert(tag.clone());
                }
            }
        }
        for (tag, ids) in &self.untag {
            for id in ids {
                if let Some(picture) = library.pictures.get_mut(id) {
                    picture.tags.remove(tag);
                }
            }
        }
        library.pictures.retain(|id, _| !self.trash.contains(id));
        for album in &mut library.albums {
            album.asset_ids.retain(|id| !self.trash.contains(id));
        }
        library
    }
}

/// The pictures shown in the folder at `path` or anywhere below it.
pub fn pictures_under(layout: &Layout, path: &[String]) -> BTreeSet<String> {
    layout.listings.iter().filter(|(key, _)| key.starts_with(path)).flat_map(|(_, listing)| listing.assets.iter().cloned()).collect()
}

/// Whether `asset_id` shows anywhere once `plan` is carried out, apart from the folders `path` lies in.
fn shows_elsewhere(declaration: &Declaration, library: &Library, plan: &Plan, asset_id: &str, path: &[String]) -> bool {
    let layout = build(declaration, &plan.applied(library));
    layout.paths_of(asset_id).iter().any(|shown| !path.starts_with(shown))
}

/// Taking away the tag folder at `path`: its tag comes off every picture in it or below it, and, where the top folder
/// is `strict`, so do their tags of its deeper levels that no other top folder of theirs has a level for (no picture
/// is left with a skipped level). A picture that then shows nowhere but in the folders above goes to the trash instead,
/// its tags unchanged, so restoring it puts it back. `None` when `path` is not a tag folder.
pub fn folder_removal(declaration: &Declaration, library: &Library, path: &[String]) -> Option<Plan> {
    let value = path.last()?.strip_prefix("t:")?;
    let place = place_of(declaration, path)?;
    let folder = place.folder;
    let level = folder.levels.iter().position(|kind| declaration.kind_of(value) == Some(kind.as_str()))?;
    let layout = build(declaration, library);
    let mut untag = Plan::default();
    for id in pictures_under(&layout, path) {
        let picture = &library.pictures[&id];
        untag.untag.entry(value.to_owned()).or_default().insert(id.clone());
        if folder.gaps == GapMode::Strict {
            let others: Vec<&TopFolder> =
                declaration.folders.iter().filter(|other| other.name != folder.name && picture.tags.contains(other.tag())).collect();
            for tag in &picture.tags {
                let deeper = declaration.kind_of(tag).is_some_and(|kind| folder.levels[level + 1..].iter().any(|level| level == kind));
                let kept_elsewhere = declaration.kind_of(tag).is_some_and(|kind| others.iter().any(|other| other.levels.iter().any(|level| level == kind)));
                if deeper && !kept_elsewhere {
                    untag.untag.entry(tag.clone()).or_default().insert(id.clone());
                }
            }
        }
    }
    // One layout with every change: a picture that shows nowhere but above the folder goes to the trash instead.
    let after = build(declaration, &untag.applied(library));
    let trash: BTreeSet<String> = pictures_under(&layout, path)
        .into_iter()
        .filter(|id| !after.paths_of(id).iter().any(|shown| !path.starts_with(shown)))
        .collect();
    let mut plan = untag;
    for ids in plan.untag.values_mut() {
        ids.retain(|id| !trash.contains(id));
    }
    plan.untag.retain(|_, ids| !ids.is_empty());
    plan.trash = trash;
    Some(plan)
}

/// Moving the pictures in the folder at `from` (and below it) to the folder at `to`: the tags of `from`'s path that
/// `to`'s lacks come off, those of `to`'s path that `from`'s lacks go on. `None` when either is not a folder of the tree.
pub fn tag_swap(declaration: &Declaration, library: &Library, from: &[String], to: &[String], pictures: &BTreeSet<String>) -> Option<Plan> {
    let (source, target) = (place_of(declaration, from)?, place_of(declaration, to)?);
    let mut plan = Plan::default();
    for id in pictures.iter().filter(|id| library.pictures.contains_key(*id)) {
        for tag in source.tags.iter().filter(|tag| !target.tags.contains(tag)) {
            plan.untag.entry(tag.clone()).or_default().insert(id.clone());
        }
        for tag in target.tags.iter().filter(|tag| !source.tags.contains(tag)) {
            plan.tag.entry(tag.clone()).or_default().insert(id.clone());
        }
    }
    Some(plan)
}

/// Deleting the picture `asset_id` from the folder at `path` where the top folder deletes by tag: its top folder's tag
/// comes off, or, if it would then show nowhere, it goes to the trash with its tags.
pub fn tag_removal(declaration: &Declaration, library: &Library, path: &[String], asset_id: &str) -> Option<Plan> {
    let place = place_of(declaration, path)?;
    let mut plan = Plan::default();
    plan.untag.entry(place.folder.tag().to_owned()).or_default().insert(asset_id.to_owned());
    if shows_elsewhere(declaration, library, &plan, asset_id, &[]) {
        Some(plan)
    } else {
        Some(Plan { trash: [asset_id.to_owned()].into_iter().collect(), ..Plan::default() })
    }
}

/// What a folder of the tree receives a file into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The folder itself: the file gets its tags.
    Folder,
    /// An album: the file gets the tags of the album's place and joins it.
    Album(String),
    /// An album made on this host and still empty, by name: the first file makes it.
    Pending(String),
}

/// Where a file put into a folder goes: its top folder, the tags it gets (the top folder's first), its target, and the
/// stack it joins (in a stack folder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place<'a> {
    pub folder: &'a TopFolder,
    pub tags: Vec<String>,
    pub target: Target,
    pub stack: Option<String>,
}

pub fn pending_key(name: &str) -> String {
    format!("p:{name}")
}

/// The place of the folder at `path`, if it is one of the tree's folders: a top folder, a declared value of each next
/// level, at most one album (a real or a pending one), and at most one stack at the end (not in a pending album, which
/// holds nothing yet). `None` for the root and anything else.
pub fn place_of<'a>(declaration: &'a Declaration, path: &[String]) -> Option<Place<'a>> {
    let (top, rest) = path.split_first()?;
    let folder = declaration.folders.iter().find(|folder| top_key(folder) == *top)?;
    let mut place = Place { folder, tags: vec![folder.tag().to_owned()], target: Target::Folder, stack: None };
    let mut after: Option<usize> = None;
    for part in rest {
        if place.stack.is_some() {
            return None;
        }
        if let Some(stack_id) = part.strip_prefix("s:") {
            if matches!(place.target, Target::Pending(_)) {
                return None;
            }
            place.stack = Some(stack_id.to_owned());
            continue;
        }
        if place.target != Target::Folder {
            return None;
        }
        match part.split_once(':')? {
            ("t", value) => {
                let kind = declaration.kind_of(value)?;
                let level = folder.next_levels(after).find(|level| folder.levels[*level] == kind)?;
                after = Some(level);
                place.tags.push(value.to_owned());
            }
            ("a", album_id) => place.target = Target::Album(album_id.to_owned()),
            ("p", name) => place.target = Target::Pending(name.to_owned()),
            _ => return None,
        }
    }
    Some(place)
}

/// A path as the declaration names it (tag values and folder names, album ids for albums), for messages.
pub fn shown_path(declaration: &Declaration, path: &[String]) -> String {
    path.iter()
        .map(|part| match part.split_once(':') {
            Some(("f", name)) => declaration.folders.iter().find(|folder| folder.name == name).map_or(name, |folder| folder.name.as_str()),
            Some(("t", tag)) => declaration.shown_name(tag),
            Some((_, rest)) => rest,
            None => part.as_str(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// What a folder stands for: its top folder's tag, the tag of each level below it, and its album.
pub fn explain(declaration: &Declaration, path: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut top: Option<&TopFolder> = None;
    let mut next = 0;
    for part in path {
        match part.split_once(':') {
            Some(("f", name)) => {
                top = declaration.folders.iter().find(|folder| folder.name == name);
                if let Some(folder) = top {
                    lines.push(format!("top folder {}: tag {}", folder.name, folder.tag()));
                }
            }
            Some(("t", tag)) => {
                let kind = declaration.kind_of(tag).unwrap_or("?");
                if let Some(level) = top.and_then(|folder| folder.levels.iter().position(|level| level == kind)) {
                    // A level passed over (`skip`): the folder holds only pictures without a tag of that kind.
                    for skipped in &top.expect("found above").levels[next.min(level)..level] {
                        lines.push(format!("{skipped}: none"));
                    }
                    next = level + 1;
                }
                lines.push(format!("{kind}: tag {tag}"));
            }
            Some(("a", album_id)) => lines.push(format!("album {album_id}")),
            Some(("s", stack_id)) => lines.push(format!("stack {stack_id}")),
            _ => {}
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone};

    const DECLARATION: &str = include_str!("../tests/example.toml");

    fn declaration() -> Declaration {
        Declaration::parse(DECLARATION).unwrap()
    }

    fn picture(id: &str, minute: u32, tags: &[&str]) -> (String, Picture) {
        let local = NaiveDate::from_ymd_opt(2026, 3, 1).unwrap().and_hms_opt(12, minute, 0).unwrap();
        let asset = Asset {
            id: id.into(),
            original_file_name: format!("{id}.jpg"),
            local_capture_time: local,
            captured_at: Utc.from_utc_datetime(&local),
            uploaded_at: Utc.from_utc_datetime(&local),
            size: Some(100),
            city: None,
            country: None,
        };
        (id.to_owned(), Picture { asset, camera: None, tags: tags.iter().map(|tag| tag.to_string()).collect() })
    }

    fn album(id: &str, name: &str, members: &[&str]) -> AlbumInfo {
        AlbumInfo {
            id: id.into(),
            name: name.into(),
            created_at: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            foreign_owner: None,
            asset_ids: members.iter().map(|id| id.to_string()).collect(),
        }
    }

    fn library(pictures: Vec<(String, Picture)>, albums: Vec<AlbumInfo>) -> Library {
        Library { pictures: pictures.into_iter().collect(), albums, tags: Vec::new(), stacks: Vec::new() }
    }

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn assets_at(layout: &Layout, parts: &[&str]) -> Vec<String> {
        layout.listings[&path(parts)].assets.clone()
    }

    fn folder_names(layout: &Layout, parts: &[&str]) -> Vec<String> {
        layout.listings[&path(parts)].folders.iter().map(|folder| folder.name.clone()).collect()
    }

    #[test]
    fn a_value_with_a_name_of_its_own_shows_that_name_and_keeps_its_tag_in_the_key() {
        let declaration = Declaration::parse(
            "[kinds.theme]\ntags = [\"food\", \"other_theme\"]\ncatchall = \"other_theme\"\n[kinds.theme.names]\nother_theme = \"other\"\n\
[kinds.occasion]\ntags = [\"dining\", \"other_occasion\"]\n[kinds.occasion.names]\ndining = \"food\"\nother_occasion = \"other\"\n\
[[folders]]\nname = \"photos\"\nlevels = [\"theme\"]\n[[folders]]\nname = \"ephemera\"\nlevels = [\"occasion\"]\n",
        )
        .unwrap();
        let layout = build(&declaration, &library(vec![picture("a", 1, &["photos", "other_theme"]), picture("b", 2, &["ephemera", "dining"])], Vec::new()));
        assert_eq!(folder_names(&layout, &["f:photos"]), ["food", "other"]);
        assert_eq!(folder_names(&layout, &["f:ephemera"]), ["food", "other"]);
        assert_eq!(assets_at(&layout, &["f:photos", "t:other_theme"]), ["a"]);
        assert_eq!(assets_at(&layout, &["f:ephemera", "t:dining"]), ["b"]);
        assert_eq!(shown_path(&declaration, &path(&["f:ephemera", "t:dining"])), "ephemera/food");
    }

    #[test]
    fn declared_folders_show_even_when_empty() {
        let layout = build(&declaration(), &Library::default());
        assert_eq!(folder_names(&layout, &[]), ["screenshots", "photos", "wallpapers", "ephemera"]);
        assert_eq!(folder_names(&layout, &["f:screenshots"]), ["laptop", "desktop"]);
        assert_eq!(folder_names(&layout, &["f:screenshots", "t:desktop"]), ["2025", "2026"]);
        assert_eq!(folder_names(&layout, &["f:screenshots", "t:desktop", "t:2026"]), ["01", "02"]);
        assert!(folder_names(&layout, &["f:screenshots", "t:desktop", "t:2026", "t:02"]).is_empty());
        assert_eq!(folder_names(&layout, &["f:photos"]), ["family", "travel", "2025", "2026"], "with skip, every later level");
        assert_eq!(folder_names(&layout, &["f:photos", "t:travel"]), ["2025", "2026"]);
        assert!(folder_names(&layout, &["f:photos", "t:2025"]).is_empty());
        assert!(layout.findings.is_empty());
    }

    #[test]
    fn a_picture_goes_as_deep_as_its_tags_reach() {
        let layout = build(
            &declaration(),
            &library(vec![picture("full", 1, &["screenshots", "laptop", "2026"]), picture("half", 2, &["screenshots", "laptop"]), picture("top", 3, &["screenshots"])], vec![]),
        );
        assert_eq!(assets_at(&layout, &["f:screenshots", "t:laptop", "t:2026"]), ["full"]);
        assert_eq!(assets_at(&layout, &["f:screenshots", "t:laptop"]), ["half"]);
        assert_eq!(assets_at(&layout, &["f:screenshots"]), ["top"]);
        assert_eq!(layout.paths_of("full"), [path(&["f:screenshots", "t:laptop", "t:2026"])]);
    }

    #[test]
    fn a_picture_with_two_top_tags_or_two_values_shows_in_each() {
        let layout = build(&declaration(), &library(vec![picture("both", 1, &["screenshots", "photos", "laptop", "desktop"])], vec![]));
        assert_eq!(
            layout.paths_of("both"),
            [path(&["f:photos"]), path(&["f:screenshots", "t:desktop"]), path(&["f:screenshots", "t:laptop"])]
        );
    }

    #[test]
    fn a_skipped_level_is_a_fault_and_not_placed() {
        let layout = build(&declaration(), &library(vec![picture("gap", 1, &["screenshots", "2026"])], vec![]));
        assert!(layout.paths_of("gap").is_empty());
        assert_eq!(
            layout.findings,
            [Finding::Gap { asset_id: "gap".into(), file_name: "gap.jpg".into(), folder: "screenshots".into(), missing: "device".into() }]
        );
    }

    #[test]
    fn with_skip_a_missing_level_is_passed_over_and_the_picture_shows_once_at_its_deepest_place() {
        let layout = build(
            &declaration(),
            &library(
                vec![
                    picture("year", 1, &["photos", "2025"]),
                    picture("theme", 2, &["photos", "travel"]),
                    picture("both", 3, &["photos", "travel", "2026"]),
                    picture("none", 4, &["photos"]),
                ],
                vec![album("summer", "Summer", &["year"])],
            ),
        );
        assert!(layout.findings.is_empty(), "no gap is a fault with skip: {:?}", layout.findings);
        assert_eq!(layout.paths_of("theme"), [path(&["f:photos", "t:travel"])]);
        assert_eq!(layout.paths_of("both"), [path(&["f:photos", "t:travel", "t:2026"])], "never also at an ancestor");
        assert_eq!(layout.paths_of("none"), [path(&["f:photos"])]);
        assert_eq!(folder_names(&layout, &["f:photos", "t:2025"]), ["Summer"], "an album passes over the level as its pictures do");
        assert_eq!(layout.paths_of("year"), [path(&["f:photos", "t:2025", "a:summer"])]);
        assert_eq!(explain(&declaration(), &path(&["f:photos", "t:2025"])), ["top folder photos: tag photos", "theme: none", "year: tag 2025"]);
        let declaration = declaration();
        let place = place_of(&declaration, &path(&["f:photos", "t:2025"])).unwrap();
        assert_eq!(place.tags, ["photos", "2025"], "a file put there gets exactly the tags of its path");
        assert!(place_of(&declaration, &path(&["f:photos", "t:2025", "t:travel"])).is_none(), "levels only go down");
    }

    fn ids(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn removing_a_strict_tag_folder_untags_what_shows_elsewhere_and_trashes_the_rest_with_its_tags() {
        let library = library(
            vec![
                picture("only", 1, &["screenshots", "laptop", "2025", "01"]),
                picture("shared", 2, &["screenshots", "laptop", "2025", "01", "photos"]),
                picture("other", 3, &["screenshots", "desktop", "2025"]),
            ],
            vec![],
        );
        let plan = folder_removal(&declaration(), &library, &path(&["f:screenshots", "t:laptop"])).unwrap();
        assert_eq!(plan.trash, ids(&["only"]), "it would show only above the folder");
        let expected: BTreeMap<String, BTreeSet<String>> =
            [("laptop".to_string(), ids(&["shared"])), ("01".to_string(), ids(&["shared"]))].into_iter().collect();
        assert_eq!(plan.untag, expected, "the year stays: photos has a year level");
        assert!(plan.tag.is_empty());
        let after = build(&declaration(), &plan.applied(&library));
        assert_eq!(after.paths_of("shared"), [path(&["f:photos", "t:2025"])]);
        assert_eq!(after.paths_of("other"), [path(&["f:screenshots", "t:desktop", "t:2025"])], "untouched");
        assert!(folder_removal(&declaration(), &library, &path(&["f:screenshots"])).is_none(), "top folders stay");
    }

    #[test]
    fn removing_a_skip_tag_folder_lets_pictures_fall_to_the_next_level_they_have() {
        let library = library(vec![picture("dated", 1, &["photos", "travel", "2026"]), picture("bare", 2, &["photos", "travel"])], vec![]);
        let plan = folder_removal(&declaration(), &library, &path(&["f:photos", "t:travel"])).unwrap();
        assert_eq!(plan.untag, [("travel".to_string(), ids(&["dated"]))].into_iter().collect::<BTreeMap<_, _>>());
        assert_eq!(plan.trash, ids(&["bare"]));
        assert_eq!(build(&declaration(), &plan.applied(&library)).paths_of("dated"), [path(&["f:photos", "t:2026"])]);
    }

    #[test]
    fn moving_swaps_the_tags_of_the_two_paths() {
        let library = library(vec![picture("shot", 1, &["screenshots", "laptop", "2025", "02"])], vec![]);
        let from = path(&["f:screenshots", "t:laptop", "t:2025"]);
        let to = path(&["f:screenshots", "t:desktop", "t:2025"]);
        let plan = tag_swap(&declaration(), &library, &from, &to, &ids(&["shot"])).unwrap();
        assert_eq!(plan.untag, [("laptop".to_string(), ids(&["shot"]))].into_iter().collect::<BTreeMap<_, _>>());
        assert_eq!(plan.tag, [("desktop".to_string(), ids(&["shot"]))].into_iter().collect::<BTreeMap<_, _>>());
        let after = build(&declaration(), &plan.applied(&library));
        assert_eq!(after.paths_of("shot"), [path(&["f:screenshots", "t:desktop", "t:2025", "t:02"])], "deeper tags stay");
        let across = tag_swap(&declaration(), &library, &path(&["f:screenshots", "t:laptop"]), &path(&["f:photos", "t:travel"]), &ids(&["shot"])).unwrap();
        assert_eq!(build(&declaration(), &across.applied(&library)).paths_of("shot"), [path(&["f:photos", "t:travel", "t:2025"])]);
    }

    #[test]
    fn deleting_by_tag_takes_the_top_tag_off_or_trashes_what_would_show_nowhere() {
        let library = library(vec![picture("both", 1, &["screenshots", "photos"]), picture("one", 2, &["screenshots"])], vec![]);
        let plan = tag_removal(&declaration(), &library, &path(&["f:screenshots"]), "both").unwrap();
        assert_eq!((plan.untag.get("screenshots").cloned(), plan.trash.len()), (Some(ids(&["both"])), 0));
        let plan = tag_removal(&declaration(), &library, &path(&["f:screenshots"]), "one").unwrap();
        assert_eq!((plan.untag.len(), plan.trash.clone()), (0, ids(&["one"])));
    }

    #[test]
    fn the_owners_trees_with_shared_kinds_an_optional_last_level_and_an_empty_layer() {
        let declaration = Declaration::parse(
            r#"
[kinds.theme]
tags = ["nature"]
[kinds.year]
tags = ["2025"]
[kinds.month]
tags = ["01"]
[kinds.device]
tags = ["laptop"]
[kinds.field]
tags = ["painting"]
[kinds.style]
tags = ["dark"]
[kinds.topic]
tags = ["cats"]
[kinds.layer]
tags = []
[kinds.format]
tags = ["wide"]
[kinds.resolution]
tags = ["4k"]
[[folders]]
name = "photos"
levels = ["theme", "year"]
gaps = "skip"
[[folders]]
name = "screenshots"
levels = ["device", "year", "month"]
[[folders]]
name = "inspirations"
levels = ["field", "style"]
[[folders]]
name = "art"
levels = ["field", "style", "year"]
[[folders]]
name = "renders"
levels = ["field", "style", "year"]
[[folders]]
name = "memes"
levels = ["year", "topic", "layer"]
[[folders]]
name = "wallpapers"
levels = ["format", "resolution"]
"#,
        )
        .unwrap();
        let library = library(
            vec![
                picture("undated", 1, &["art", "painting", "dark"]),
                picture("dated", 2, &["art", "renders", "painting", "dark", "2025"]),
                picture("meme", 3, &["memes", "2025", "cats"]),
            ],
            vec![],
        );
        let layout = build(&declaration, &library);
        assert!(layout.findings.is_empty(), "{:?}", layout.findings);
        assert_eq!(layout.paths_of("undated"), [path(&["f:art", "t:painting", "t:dark"])], "the year is optional at the end");
        assert_eq!(layout.paths_of("dated"), [path(&["f:art", "t:painting", "t:dark", "t:2025"]), path(&["f:renders", "t:painting", "t:dark", "t:2025"])]);
        assert_eq!(layout.paths_of("meme"), [path(&["f:memes", "t:2025", "t:cats"])]);
        assert!(folder_names(&layout, &["f:memes", "t:2025", "t:cats"]).is_empty(), "an empty layer shows no folders yet");
    }

    #[test]
    fn faults_of_untagged_pictures_and_tags_nobody_shows() {
        let layout = build(
            &declaration(),
            &library(vec![picture("none", 1, &[]), picture("odd", 2, &["photos", "holiday"]), picture("lost", 3, &["photos", "laptop"])], vec![]),
        );
        assert_eq!(
            layout.findings,
            [
                Finding::Untagged { asset_id: "none".into(), file_name: "none.jpg".into() },
                Finding::UndeclaredTag { asset_id: "odd".into(), file_name: "odd.jpg".into(), tag: "holiday".into() },
                Finding::UnshownTag { asset_id: "lost".into(), file_name: "lost.jpg".into(), tag: "laptop".into() },
            ]
        );
        assert_eq!(assets_at(&layout, &["f:photos"]), ["odd", "lost"]);
    }

    #[test]
    fn an_album_sits_where_all_its_pictures_meet_and_holds_them_alone() {
        let layout = build(
            &declaration(),
            &library(
                vec![
                    picture("one", 1, &["screenshots", "laptop", "2025"]),
                    picture("two", 2, &["screenshots", "laptop", "2026"]),
                    picture("loose", 3, &["screenshots", "laptop", "2026"]),
                    picture("stray", 4, &[]),
                ],
                vec![album("trip", "Trip", &["one", "two", "stray"])],
            ),
        );
        assert_eq!(folder_names(&layout, &["f:screenshots", "t:laptop"]), ["2025", "2026", "Trip"]);
        assert_eq!(assets_at(&layout, &["f:screenshots", "t:laptop", "a:trip"]), ["one", "two", "stray"]);
        assert!(assets_at(&layout, &["f:screenshots", "t:laptop", "t:2025"]).is_empty(), "album pictures do not show outside it");
        assert_eq!(assets_at(&layout, &["f:screenshots", "t:laptop", "t:2026"]), ["loose"]);
    }

    #[test]
    fn albums_over_several_folders_or_without_tags_show_nowhere() {
        let layout = build(
            &declaration(),
            &library(
                vec![picture("shot", 1, &["screenshots"]), picture("photo", 2, &["photos"]), picture("bare", 3, &[])],
                vec![album("mixed", "Mixed", &["shot", "photo"]), album("bare", "Bare", &["bare"]), album("empty", "Empty", &[])],
            ),
        );
        assert_eq!(layout.paths_of("shot"), [path(&["f:screenshots"])]);
        assert!(layout.findings.contains(&Finding::AlbumStretches {
            album_id: "mixed".into(),
            name: "Mixed".into(),
            folders: vec!["photos".into(), "screenshots".into()]
        }));
        assert!(layout.findings.contains(&Finding::AlbumUnplaced { album_id: "bare".into(), name: "Bare".into() }));
        assert!(layout.findings.contains(&Finding::AlbumUnplaced { album_id: "empty".into(), name: "Empty".into() }));
    }

    #[test]
    fn an_album_named_as_a_tag_folder_beside_it_is_a_clash_and_the_folder_keeps_its_name() {
        let declaration = declaration();
        let layout = build(&declaration, &library(vec![picture("one", 1, &["screenshots", "laptop"])], vec![album("x", "2026", &["one"])]));
        assert_eq!(
            layout.findings,
            [Finding::AlbumClash { album_id: "x".into(), name: "2026".into(), path: "screenshots/laptop".into() }]
        );
        let listing = &layout.listings[&path(&["f:screenshots", "t:laptop"])];
        let extension = immich_mount_core::tree::ExtensionListing { folders: listing.folders.clone(), assets: Vec::new() };
        let names = immich_mount_core::tree::extension_names(&extension, &HashMap::from([("a:x".to_owned(), "2026".to_owned())]));
        assert_eq!(names["t:2026"], "2026");
        assert_eq!(names["a:x"], "2026_b");
    }

    #[test]
    fn a_folder_path_gives_the_tags_and_the_target_of_a_file_put_there() {
        let declaration = declaration();
        let place = place_of(&declaration, &path(&["f:screenshots", "t:laptop"])).unwrap();
        assert_eq!((place.folder.name.as_str(), place.tags.clone(), place.target), ("screenshots", vec!["screenshots".to_owned(), "laptop".to_owned()], Target::Folder));
        let album = place_of(&declaration, &path(&["f:screenshots", "t:laptop", "a:trip"])).unwrap();
        assert_eq!((album.tags.len(), album.target), (2, Target::Album("trip".into())));
        assert_eq!(place_of(&declaration, &path(&["f:photos", "p:Trip"])).unwrap().target, Target::Pending("Trip".into()));
        assert_eq!(place_of(&declaration, &path(&["f:wallpapers"])).unwrap().tags, ["wallpaper"]);
        for wrong in [&[][..], &["f:none"], &["f:screenshots", "t:2026"], &["f:photos", "t:laptop"], &["f:photos", "a:x", "a:y"], &["f:photos", "x"]] {
            assert!(place_of(&declaration, &path(wrong)).is_none(), "{wrong:?}");
        }
    }

    #[test]
    fn explain_names_the_tags_of_a_folder() {
        let lines = explain(&declaration(), &path(&["f:screenshots", "t:laptop", "t:2026"]));
        assert_eq!(lines, ["top folder screenshots: tag screenshots", "device: tag laptop", "year: tag 2026"]);
    }

    fn named(id: &str, minute: u32, name: &str, tags: &[&str]) -> (String, Picture) {
        let (id, mut picture) = picture(id, minute, tags);
        picture.asset.original_file_name = name.into();
        (id, picture)
    }

    fn stack(id: &str, lead_name: &str, members: &[&str]) -> StackInfo {
        StackInfo { id: id.into(), lead: members[0].into(), lead_name: lead_name.into(), members: members.iter().map(|id| id.to_string()).collect() }
    }

    fn stacked() -> Library {
        // The lead was uploaded last: inside the folder it still comes first, as the numbering has it.
        let pictures = vec![
            named("s1", 30, "lake_mountains_1.jpg", &["photos", "family"]),
            named("s2", 10, "lake_mountains_2.jpg", &["photos", "family"]),
            named("s3", 20, "lake_mountains_3.jpg", &["photos", "family"]),
            named("x", 5, "beach.jpg", &["photos", "family"]),
        ];
        let mut library = library(pictures, Vec::new());
        library.stacks = vec![stack("st", "lake_mountains_1.jpg", &["s1", "s2", "s3"])];
        library
    }

    #[test]
    fn a_stack_is_one_folder_where_its_lead_shows_named_after_the_lead_and_holding_its_members_lead_first() {
        let layout = build(&declaration(), &stacked());
        assert_eq!(assets_at(&layout, &["f:photos", "t:family"]), ["x"], "the members do not show beside their folder");
        let folder = layout.listings[&path(&["f:photos", "t:family"])].folders.iter().find(|folder| folder.key == "s:st").expect("the stack folder");
        assert_eq!(folder.name, "lake_mountains");
        assert!(!folder.reserved, "a clash with a file or an album marks it like any other name");
        assert_eq!(assets_at(&layout, &["f:photos", "t:family", "s:st"]), ["s1", "s2", "s3"]);
        assert_eq!(layout.paths_of("s2"), [path(&["f:photos", "t:family"])], "a member shows where its stack folder is");
    }

    #[test]
    fn the_stack_folder_name_drops_the_extension_and_the_leads_number_only() {
        for (lead, folder) in [("lake_mountains_1.jpg", "lake_mountains"), ("img_0001.jpg", "img_0001"), ("beach.jpg", "beach"), ("x_12.png", "x_12"), ("_1.jpg", "_1"), (".jpg", ".jpg")] {
            assert_eq!(stack_folder_name(lead), folder, "{lead}");
        }
    }

    #[test]
    fn a_stack_folder_clashing_with_an_album_or_a_file_gets_the_clash_marker() {
        let mut library = stacked();
        library.albums.push(album("al", "lake_mountains", &[]));
        library.pictures.insert("y".into(), named("y", 1, "lake_mountains", &["photos", "family"]).1);
        let layout = build(&declaration(), &library);
        let listing = &layout.listings[&path(&["f:photos", "t:family"])];
        let shown = shown_listing(listing, &library);
        let names = immich_mount_core::tree::extension_names(&shown, &HashMap::new());
        let mut all: Vec<&str> = names.values().map(String::as_str).collect();
        all.sort();
        assert!(all.contains(&"lake_mountains_b"), "{all:?}");
        assert!(all.contains(&"lake_mountains"), "{all:?}");
    }

    fn shown_listing(listing: &Listing, library: &Library) -> immich_mount_core::tree::ExtensionListing {
        immich_mount_core::tree::ExtensionListing {
            folders: listing.folders.clone(),
            assets: listing.assets.iter().map(|id| library.pictures[id].asset.clone()).collect(),
        }
    }

    #[test]
    fn a_stack_in_an_album_shows_inside_the_album_folder() {
        let mut library = stacked();
        library.albums.push(album("trip", "Trip", &["s1", "s2", "s3"]));
        let layout = build(&declaration(), &library);
        assert_eq!(assets_at(&layout, &["f:photos", "t:family", "a:trip"]), Vec::<String>::new());
        assert_eq!(folder_names(&layout, &["f:photos", "t:family", "a:trip"]), ["lake_mountains"]);
        assert_eq!(assets_at(&layout, &["f:photos", "t:family", "a:trip", "s:st"]), ["s1", "s2", "s3"]);
        assert!(!layout.listings.contains_key(&path(&["f:photos", "t:family", "s:st"])), "not outside the album");
    }

    #[test]
    fn without_its_lead_a_stack_shows_where_its_first_member_shown_is_and_without_members_not_at_all() {
        let mut library = stacked();
        library.pictures.remove("s1");
        let layout = build(&declaration(), &library);
        assert_eq!(assets_at(&layout, &["f:photos", "t:family", "s:st"]), ["s2", "s3"]);
        assert_eq!(folder_names(&layout, &["f:photos", "t:family"])[2..], ["lake_mountains"], "the name stays the lead's");
        library.pictures.remove("s2");
        let layout = build(&declaration(), &library);
        assert_eq!(assets_at(&layout, &["f:photos", "t:family", "s:st"]), ["s3"], "one left still shows in its folder, so a deletion file by file ends");
        library.pictures.remove("s3");
        let layout = build(&declaration(), &library);
        assert!(!layout.listings.keys().any(|key| is_stack_path(key)));
    }

    #[test]
    fn a_stack_folder_is_a_place_told_apart_from_an_album_by_its_key() {
        let declaration = declaration();
        let place = place_of(&declaration, &path(&["f:photos", "t:family", "s:st"])).unwrap();
        assert_eq!((place.tags.as_slice(), &place.target, place.stack.as_deref()), (&["photos".to_owned(), "family".to_owned()][..], &Target::Folder, Some("st")));
        let place = place_of(&declaration, &path(&["f:photos", "a:trip", "s:st"])).unwrap();
        assert_eq!((&place.target, place.stack.as_deref()), (&Target::Album("trip".into()), Some("st")));
        assert!(place_of(&declaration, &path(&["f:photos", "a:trip"])).unwrap().stack.is_none());
        for refused in [&["f:photos", "p:new", "s:st"][..], &["f:photos", "s:st", "t:family"], &["f:photos", "s:st", "a:trip"], &["f:photos", "s:a", "s:b"], &["s:st"]] {
            assert!(place_of(&declaration, &path(refused)).is_none(), "{refused:?}");
        }
        assert_eq!(explain(&declaration, &path(&["f:photos", "s:st"])).last().map(String::as_str), Some("stack st"));
    }

    #[test]
    fn deleting_a_member_by_tag_trashes_it_when_it_would_show_nowhere_else() {
        let pictures = vec![named("a", 1, "shot_1.png", &["screenshots", "laptop", "2026", "01"]), named("b", 2, "shot_2.png", &["screenshots", "laptop", "2026", "01"])];
        let mut library = library(pictures, Vec::new());
        library.stacks = vec![stack("st", "shot_1.png", &["a", "b"])];
        let folder = path(&["f:screenshots", "t:laptop", "t:2026", "t:01", "s:st"]);
        let plan = tag_removal(&declaration(), &library, &folder, "b").unwrap();
        assert_eq!(plan.trash, ids(&["b"]));
        assert!(plan.untag.is_empty());
    }

    #[test]
    fn removing_a_tag_folder_counts_the_pictures_in_its_stack_folders() {
        let plan = folder_removal(&declaration(), &stacked(), &path(&["f:photos", "t:family"])).unwrap();
        assert_eq!(plan.trash, ids(&["s1", "s2", "s3", "x"]), "they would show nowhere else");
    }
}
