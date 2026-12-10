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
//!
//! Folders are keyed by parts: `f:<top folder>`, `t:<tag>` and `a:<album id>`, from the root down.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Utc};
use immich_mount_core::model::Asset;
use immich_mount_core::tree::ExtensionFolder;
use serde::Serialize;

use crate::declaration::{Declaration, GapMode, TopFolder};

/// A picture and the values of every tag of the user's on it.
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    pub asset: Asset,
    pub tags: BTreeSet<String>,
}

/// An album, with the ids of its pictures.
#[derive(Debug, Clone, PartialEq)]
pub struct AlbumInfo {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    /// The owner's email, when another user owns it; `None` for the user's own album.
    pub foreign_owner: Option<String>,
    pub asset_ids: Vec<String>,
}

/// What the layout is made from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Library {
    /// By Asset id.
    pub pictures: BTreeMap<String, Picture>,
    pub albums: Vec<AlbumInfo>,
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
    /// A level is skipped: the picture is not placed in this top folder.
    Gap { asset_id: String, file_name: String, folder: String, missing: String },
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
    /// Every folder path that holds the picture.
    pub fn paths_of(&self, asset_id: &str) -> Vec<Vec<String>> {
        let mut paths: Vec<Vec<String>> =
            self.listings.iter().filter(|(_, listing)| listing.assets.iter().any(|id| id == asset_id)).map(|(path, _)| path.clone()).collect();
        paths.sort();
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
        for album in &library.albums {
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

    for album in &library.albums {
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
    layout.findings.sort();
    layout
}

/// The declared folders below `path`, whose deepest tag is of level `after`: every value of the next level (with
/// `skip`, of every later level), empty ones included, and their folders in turn.
fn skeleton(declaration: &Declaration, folder: &TopFolder, after: Option<usize>, path: Vec<String>, listings: &mut HashMap<Vec<String>, Listing>) {
    let children: Vec<(usize, &String)> =
        folder.next_levels(after).flat_map(|level| declaration.kinds[&folder.levels[level]].tags.iter().map(move |value| (level, value))).collect();
    listings.insert(path.clone(), Listing { folders: children.iter().map(|(_, value)| reserved(tag_key(value), value)).collect(), assets: Vec::new() });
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

/// Where a file put into a folder goes: its top folder, the tags it gets (the top folder's first), and its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place<'a> {
    pub folder: &'a TopFolder,
    pub tags: Vec<String>,
    pub target: Target,
}

pub fn pending_key(name: &str) -> String {
    format!("p:{name}")
}

/// The place of the folder at `path`, if it is one of the tree's folders: a top folder, a declared value of each next
/// level, and at most one album (a real or a pending one) at the end. `None` for the root and anything else.
pub fn place_of<'a>(declaration: &'a Declaration, path: &[String]) -> Option<Place<'a>> {
    let (top, rest) = path.split_first()?;
    let folder = declaration.folders.iter().find(|folder| top_key(folder) == *top)?;
    let mut place = Place { folder, tags: vec![folder.tag().to_owned()], target: Target::Folder };
    let mut after: Option<usize> = None;
    for part in rest {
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
        (id.to_owned(), Picture { asset, tags: tags.iter().map(|tag| tag.to_string()).collect() })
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
        Library { pictures: pictures.into_iter().collect(), albums }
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
    fn declared_folders_show_even_when_empty() {
        let layout = build(&declaration(), &Library::default());
        assert_eq!(folder_names(&layout, &[]), ["screenshots", "photos", "wallpapers"]);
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
}
