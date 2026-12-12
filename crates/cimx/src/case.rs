//! Names are lower case: every tag, tag folder, album and file name this tool makes or accepts, and the names it finds
//! in the Gallery are read in lower case. Two names that differ only by case are one name, so a lookup ignores case
//! and resolves to the lower-case one, and a folder made under a name that differs only by case is the folder that is
//! there already.
//!
//! The operating systems and apps that save into their own Pictures folder (mapped to this tree) make folders of
//! their own names there (`Screenshots`, `Camera Roll`, `Screen Recordings`). An alias sends such a name, at the root,
//! to the place in the tree where its pictures belong; it is resolved, never listed. Aliases are declared
//! (`[[aliases]]`); without any, the built-in set below applies.
//!
//! The Gallery may already hold names in upper case and twins that differ only by case: [`plan`] lists what lowering
//! them takes (a rename, or a merge into the lower-case twin), and [`apply`] carries it out.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use immich_api::{AlbumChanges, AssetQuery, Client, TagChanges};
use immich_mount_core::naming::clash_key;
use serde::{Deserialize, Serialize};

/// A name in lower case (Unicode composed first, so `é` written two ways is one name).
pub fn lower(name: &str) -> String {
    clash_key(name)
}

/// Whether two names are one name: equal once lowered.
pub fn same(left: &str, right: &str) -> bool {
    left == right || lower(left) == lower(right)
}

/// A name an operating system or an app gives a folder of its own inside the Pictures folder, and the folder of the
/// tree its pictures belong in (a top folder's name; the name matches without case).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Alias {
    pub name: String,
    pub folder: String,
}

/// The aliases that apply when the declaration names none. Only names whose place the trees settle:
/// - `Screenshots`: Windows (Snipping Tool, Print Screen), GNOME and KDE (Spectacle) save screen captures there;
///   they belong in `screenshots` (a name that differs only by case needs no alias, it is listed for clarity).
/// - `Screen Recordings`: Windows' Snipping Tool and the phone's album of that name; the phone's album already counts
///   as a source of `screenshots`, so its pictures go there.
/// - `Camera Roll` and `Camera`: Windows' Camera app and the Linux camera apps (GNOME Snapshot, Cheese) save the
///   pictures a camera of ours took; they belong in `photos`.
///
/// Left out on purpose, as the trees give them no place: `Saved Pictures` (Windows: pictures saved from elsewhere)
/// and `Feedback` (Windows' feedback hub). A name without an alias is refused at the root.
pub fn default_aliases() -> Vec<Alias> {
    [("Screenshots", "screenshots"), ("Screen Recordings", "screenshots"), ("Camera Roll", "photos"), ("Camera", "photos")]
        .into_iter()
        .map(|(name, folder)| Alias { name: name.to_owned(), folder: folder.to_owned() })
        .collect()
}

/// The folder a name given at the root means: the alias's folder, if one matches (case ignored).
pub fn alias_of<'a>(aliases: &'a [Alias], name: &str) -> Option<&'a str> {
    aliases.iter().find(|alias| same(&alias.name, name)).map(|alias| alias.folder.as_str())
}

/// Tags by their lower-case value, from (value, id) pairs: of twins, the one already in lower case wins.
pub fn ids_by_lower_value(pairs: impl IntoIterator<Item = (String, String)>) -> std::collections::HashMap<String, String> {
    let mut ids = std::collections::HashMap::new();
    for (value, id) in pairs {
        let wanted = lower(&value);
        if value == wanted || !ids.contains_key(&wanted) {
            ids.insert(wanted, id);
        }
    }
    ids
}

/// A tag as the plan needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagFacts {
    pub id: String,
    /// Its own name, the last part of its path.
    pub name: String,
    /// Its full path (`parent/child`).
    pub value: String,
    pub created_at: DateTime<Utc>,
    /// Whether another tag has it as its parent.
    pub has_children: bool,
    pub pictures: Vec<String>,
}

/// An album as the plan needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumFacts {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub description: String,
    /// Shared with others, or by a link: a merge would take it from them.
    pub shared: bool,
    /// Another account owns it.
    pub foreign: bool,
    pub pictures: Vec<String>,
}

/// One step of lowering the names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// Give the tag its lower-case name.
    RenameTag { id: String, from: String, to: String, pictures: usize },
    /// Give the twin's pictures the kept tag, then delete the twin.
    MergeTag { id: String, from: String, into_id: String, into: String, pictures: Vec<String> },
    /// Give the album its lower-case name.
    RenameAlbum { id: String, from: String, to: String, pictures: usize },
    /// Put the twin's pictures into the kept album, then delete the twin (its pictures stay).
    MergeAlbum { id: String, from: String, into_id: String, into: String, pictures: Vec<String>, description: String },
    /// Left for a person, with the reason.
    Refused { kind: String, name: String, reason: String },
}

impl Step {
    /// The step in one line, as the dry run prints it.
    pub fn line(&self) -> String {
        match self {
            Step::RenameTag { from, to, pictures, .. } => format!("tag    rename  {from:?} -> {to:?}  ({})", count(*pictures)),
            Step::MergeTag { from, into, pictures, .. } => format!("tag    merge   {from:?} into {into:?}  ({} get {into:?}, then {from:?} is deleted)", count(pictures.len())),
            Step::RenameAlbum { from, to, pictures, .. } => format!("album  rename  {from:?} -> {to:?}  ({})", count(*pictures)),
            Step::MergeAlbum { from, into, pictures, description, .. } => {
                let dropped = if description.is_empty() { String::new() } else { format!("; its description is dropped: {description:?}") };
                format!("album  merge   {from:?} into {into:?}  ({} join {into:?}, then the album {from:?} is deleted, its pictures stay{dropped})", count(pictures.len()))
            }
            Step::Refused { kind, name, reason } => format!("{kind:<6} left   {name:?}: {reason}"),
        }
    }
}

fn count(pictures: usize) -> String {
    if pictures == 1 { "1 picture".to_owned() } else { format!("{pictures} pictures") }
}

/// What lowering every name takes: per group of names that are one name, the one kept is renamed if it must be, and
/// every twin is merged into it. The tag kept is the one already in lower case, else the oldest. The album kept is one
/// not shared and NOT in lower case, oldest first: a phone's album sync creates its album under the phone's own name (`Screenshots`)
/// and from then on finds it by its id, by its exact name only when that link is gone, so deleting the phone's album
/// would make the phone create it again under its own case, while renaming it keeps the link. Our own tools find
/// albums by name without case. A twin that cannot be merged without loss (a shared or foreign album, a tag with tags
/// below it) is left for a person. Renames come last, so a kept tag or album is renamed after its twins are gone.
pub fn plan(tags: &[TagFacts], albums: &[AlbumFacts]) -> Vec<Step> {
    let mut merges = Vec::new();
    let mut renames = Vec::new();
    let mut tag_groups: BTreeMap<String, Vec<&TagFacts>> = BTreeMap::new();
    for tag in tags {
        tag_groups.entry(lower(&tag.value)).or_default().push(tag);
    }
    for (wanted, mut group) in tag_groups {
        group.sort_by(|left, right| (left.value != wanted, left.created_at, &left.id).cmp(&(right.value != wanted, right.created_at, &right.id)));
        let kept = group[0];
        for twin in &group[1..] {
            if twin.has_children {
                merges.push(Step::Refused { kind: "tag".into(), name: twin.value.clone(), reason: format!("a twin of {:?} with tags below it: merge those by hand first", kept.value) });
                continue;
            }
            let pictures = twin.pictures.iter().filter(|id| !kept.pictures.contains(id)).cloned().collect();
            merges.push(Step::MergeTag { id: twin.id.clone(), from: twin.value.clone(), into_id: kept.id.clone(), into: kept.value.clone(), pictures });
        }
        if kept.name != lower(&kept.name) {
            renames.push(Step::RenameTag { id: kept.id.clone(), from: kept.value.clone(), to: lower(&kept.name), pictures: kept.pictures.len() });
        }
    }
    let mut album_groups: BTreeMap<String, Vec<&AlbumFacts>> = BTreeMap::new();
    for album in albums.iter().filter(|album| !album.foreign) {
        album_groups.entry(lower(&album.name)).or_default().push(album);
    }
    for album in albums.iter().filter(|album| album.foreign && album.name != lower(&album.name)) {
        renames.push(Step::Refused { kind: "album".into(), name: album.name.clone(), reason: "another account owns it: only its owner can rename it".into() });
    }
    for (wanted, mut group) in album_groups {
        group.sort_by(|left, right| (left.shared, left.name == wanted, left.created_at, &left.id).cmp(&(right.shared, right.name == wanted, right.created_at, &right.id)));
        let kept = group[0];
        for twin in &group[1..] {
            if twin.shared {
                merges.push(Step::Refused { kind: "album".into(), name: twin.name.clone(), reason: format!("a twin of {:?} that is shared: merging would take it from the others", kept.name) });
                continue;
            }
            let pictures = twin.pictures.iter().filter(|id| !kept.pictures.contains(id)).cloned().collect();
            merges.push(Step::MergeAlbum {
                id: twin.id.clone(),
                from: twin.name.clone(),
                into_id: kept.id.clone(),
                into: kept.name.clone(),
                pictures,
                description: twin.description.clone(),
            });
        }
        if kept.name != wanted {
            renames.push(Step::RenameAlbum { id: kept.id.clone(), from: kept.name.clone(), to: wanted, pictures: kept.pictures.len() });
        }
    }
    merges.extend(renames);
    merges
}

/// Narrow a run to the named albums (compared without case, so `Screenshots` also takes its twin `screenshots`). No
/// tag is touched in a narrowed run. An empty list leaves everything in.
pub fn restrict(tags: &mut Vec<TagFacts>, albums: &mut Vec<AlbumFacts>, names: &[String]) {
    if names.is_empty() {
        return;
    }
    let wanted: BTreeSet<String> = names.iter().map(|name| lower(name)).collect();
    tags.clear();
    albums.retain(|album| wanted.contains(&lower(&album.name)));
}

/// What a guard pass must look at: whether any tag name is not in lower case, and the names of the own albums that
/// are not. Both empty: nothing to do, and the pass costs two listings.
pub fn upper_case_names<'a>(tag_names: impl IntoIterator<Item = &'a str>, own_album_names: impl IntoIterator<Item = &'a str>) -> (bool, Vec<String>) {
    let tags = tag_names.into_iter().any(|name| name != lower(name));
    let albums = own_album_names.into_iter().filter(|name| *name != lower(name)).map(str::to_owned).collect();
    (tags, albums)
}

/// The standing guard, run in the keeper's pass that an event woke: when a tag or an own album came in upper case
/// (a phone's album sync, an upload that made a tag), lower it and merge its twins, as `cimx case --apply` does;
/// otherwise only the tags and albums are listed. Returns the step lines, without the ones left for a person.
pub async fn guard(client: &Client) -> anyhow::Result<Vec<String>> {
    let me = client.me().await.ok().map(|me| me.id);
    let all_tags = client.tags().await?;
    let all_albums = client.albums().await?;
    let own = all_albums.iter().filter(|album| !matches!((album.owner(), &me), (Some(owner), Some(me)) if owner.id != *me));
    let (tags_upper, names) = upper_case_names(all_tags.iter().map(|tag| tag.name.as_str()), own.map(|album| album.name.as_str()));
    if !tags_upper && names.is_empty() {
        return Ok(Vec::new());
    }
    let (mut tags, mut albums) = read(client).await?;
    if !tags_upper {
        tags.clear();
    }
    albums.retain(|album| names.iter().any(|name| same(name, &album.name)));
    let lines = apply(client, &plan(&tags, &albums)).await;
    Ok(lines.into_iter().filter(|line| !line.ends_with("\tleft")).collect())
}

/// Read every tag and album of the account with their pictures (timeline and archive), for [`plan`].
pub async fn read(client: &Client) -> anyhow::Result<(Vec<TagFacts>, Vec<AlbumFacts>)> {
    let me = client.me().await.ok().map(|me| me.id);
    let all_tags = client.tags().await?;
    let parents: BTreeSet<String> = all_tags.iter().filter_map(|tag| tag.parent_id.clone()).collect();
    let mut tags = Vec::new();
    for tag in all_tags {
        let query = AssetQuery { tag_ids: Some(vec![tag.id.clone()]), ..AssetQuery::default() };
        let pictures = client.search_all_assets(&query, 1000).await?.into_iter().map(|asset| asset.id).collect();
        tags.push(TagFacts { has_children: parents.contains(&tag.id), id: tag.id, name: tag.name, value: tag.value, created_at: tag.created_at, pictures });
    }
    let mut albums = Vec::new();
    for album in client.albums().await? {
        let foreign = matches!((album.owner(), &me), (Some(owner), Some(me)) if owner.id != *me);
        let query = AssetQuery { album_ids: Some(vec![album.id.clone()]), ..AssetQuery::default() };
        let pictures = client.search_all_assets(&query, 1000).await?.into_iter().map(|asset| asset.id).collect();
        let shared = album.shared || album.has_shared_link;
        albums.push(AlbumFacts { id: album.id, name: album.name, created_at: album.created_at, description: album.description, shared, foreign, pictures });
    }
    Ok((tags, albums))
}

/// Carry out the steps in order; one line per step, `done` or the error. A failed merge leaves its twin in place (the
/// twin is deleted only after its pictures are in), so running again finishes it.
pub async fn apply(client: &Client, steps: &[Step]) -> Vec<String> {
    let mut lines = Vec::new();
    for step in steps {
        let outcome: anyhow::Result<()> = async {
            match step {
                Step::RenameTag { id, to, .. } => {
                    client.update_tag(id, &TagChanges { name: Some(to.clone()), ..TagChanges::default() }).await?;
                }
                Step::MergeTag { id, into_id, pictures, .. } => {
                    for chunk in pictures.chunks(500) {
                        client.tag_assets_with(std::slice::from_ref(into_id), chunk).await?;
                    }
                    client.delete_tag(id).await?;
                }
                Step::RenameAlbum { id, to, .. } => {
                    client.update_album(id, &AlbumChanges { name: Some(to.clone()), ..AlbumChanges::default() }).await?;
                }
                Step::MergeAlbum { id, into_id, pictures, .. } => {
                    for chunk in pictures.chunks(500) {
                        client.add_assets_to_album(into_id, chunk).await?;
                    }
                    client.delete_album(id).await?;
                }
                Step::Refused { .. } => {}
            }
            Ok(())
        }
        .await;
        let verdict = match (&outcome, step) {
            (_, Step::Refused { .. }) => "left".to_owned(),
            (Ok(()), _) => "done".to_owned(),
            (Err(error), _) => format!("failed: {error}"),
        };
        lines.push(format!("{}\t{verdict}", step.line()));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: u32) -> DateTime<Utc> {
        chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, day, 0, 0, 0).unwrap()
    }

    fn tag(id: &str, value: &str, day: u32, pictures: &[&str]) -> TagFacts {
        let name = value.rsplit('/').next().unwrap().to_owned();
        TagFacts { id: id.into(), name, value: value.into(), created_at: at(day), has_children: false, pictures: pictures.iter().map(|id| (*id).to_owned()).collect() }
    }

    fn album(id: &str, name: &str, day: u32, pictures: &[&str]) -> AlbumFacts {
        AlbumFacts {
            id: id.into(),
            name: name.into(),
            created_at: at(day),
            description: String::new(),
            shared: false,
            foreign: false,
            pictures: pictures.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    #[test]
    fn names_are_one_name_without_case() {
        assert!(same("Screenshots", "screenshots"));
        assert!(!same("screenshot", "screenshots"));
        assert_eq!(lower("Camera Roll"), "camera roll");
        assert_eq!(lower("E\u{301}T\u{c9}"), "\u{e9}t\u{e9}", "composed before lowering");
    }

    #[test]
    fn a_tag_is_found_by_its_lower_case_value_and_the_lower_case_twin_wins() {
        let ids = ids_by_lower_value([("screenshots", "lower"), ("Screenshots", "upper"), ("Travel", "travel")].map(|(value, id)| (value.to_owned(), id.to_owned())));
        assert_eq!(ids["screenshots"], "lower");
        assert_eq!(ids["travel"], "travel");
        assert!(!ids.contains_key("Travel"));
    }

    #[test]
    fn aliases_resolve_without_case_and_only_declared_ones() {
        let aliases = default_aliases();
        assert_eq!(alias_of(&aliases, "Camera Roll"), Some("photos"));
        assert_eq!(alias_of(&aliases, "SCREENSHOTS"), Some("screenshots"));
        assert_eq!(alias_of(&aliases, "screen recordings"), Some("screenshots"));
        assert_eq!(alias_of(&aliases, "Saved Pictures"), None, "the trees give it no place");
    }

    #[test]
    fn a_tag_twin_is_merged_into_the_lower_case_one_an_album_twin_into_the_phones_and_a_lone_upper_case_name_is_renamed() {
        let steps = plan(
            &[tag("t1", "Screenshots", 1, &["a", "b"]), tag("t2", "screenshots", 2, &["b", "c"]), tag("t3", "Travel", 1, &["d"]), tag("t4", "2026", 1, &["e"])],
            &[album("a1", "Screenshots", 3, &["a", "b"]), album("a2", "screenshots", 1, &["b", "c"]), album("a3", "Recently Saved", 1, &["x"]), album("a4", "trip", 1, &[])],
        );
        assert_eq!(
            steps,
            [
                Step::MergeTag { id: "t1".into(), from: "Screenshots".into(), into_id: "t2".into(), into: "screenshots".into(), pictures: vec!["a".into()] },
                Step::MergeAlbum {
                    id: "a2".into(),
                    from: "screenshots".into(),
                    into_id: "a1".into(),
                    into: "Screenshots".into(),
                    pictures: vec!["c".into()],
                    description: String::new()
                },
                Step::RenameTag { id: "t3".into(), from: "Travel".into(), to: "travel".into(), pictures: 1 },
                Step::RenameAlbum { id: "a3".into(), from: "Recently Saved".into(), to: "recently saved".into(), pictures: 1 },
                Step::RenameAlbum { id: "a1".into(), from: "Screenshots".into(), to: "screenshots".into(), pictures: 2 },
            ]
        );
    }

    #[test]
    fn a_run_narrowed_to_albums_takes_their_twins_and_no_tag() {
        let mut tags = vec![tag("t", "Travel", 1, &[])];
        let mut albums = vec![album("a", "Screenshots", 1, &[]), album("b", "screenshots", 2, &[]), album("c", "Recents", 1, &[])];
        restrict(&mut tags, &mut albums, &["SCREENSHOTS".to_owned()]);
        assert!(tags.is_empty());
        assert_eq!(albums.iter().map(|album| album.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        let mut all = vec![album("c", "Recents", 1, &[])];
        restrict(&mut tags, &mut all, &[]);
        assert_eq!(all.len(), 1, "no names: everything stays in");
    }

    #[test]
    fn the_guard_looks_only_at_names_not_in_lower_case() {
        assert_eq!(upper_case_names(["photos", "2026"], ["screenshots", "trip"]), (false, vec![]));
        assert_eq!(upper_case_names(["photos", "Travel"], ["Screenshots", "screenshots", "Recents"]), (true, vec!["Screenshots".to_owned(), "Recents".to_owned()]));
    }

    #[test]
    fn without_a_lower_case_twin_the_oldest_is_kept_and_renamed_after_the_merge() {
        let steps = plan(&[], &[album("new", "TRIP", 5, &["a"]), album("old", "Trip", 1, &["b"])]);
        assert!(matches!(&steps[0], Step::MergeAlbum { id, into_id, .. } if id == "new" && into_id == "old"));
        assert!(matches!(&steps[1], Step::RenameAlbum { id, to, .. } if id == "old" && to == "trip"));
        assert_eq!(steps.len(), 2);
    }

    #[test]
    fn what_cannot_be_merged_without_loss_is_left_for_a_person() {
        let mut shared = album("s", "Family", 2, &["a"]);
        shared.shared = true;
        let mut foreign = album("f", "Theirs", 1, &[]);
        foreign.foreign = true;
        let mut parent = tag("p", "Places", 2, &[]);
        parent.has_children = true;
        let steps = plan(&[tag("q", "places", 1, &[]), parent], &[album("k", "family", 1, &[]), shared, foreign]);
        let left: Vec<&str> = steps.iter().filter_map(|step| if let Step::Refused { name, .. } = step { Some(name.as_str()) } else { None }).collect();
        assert_eq!(left, ["Places", "Family", "Theirs"]);
        assert_eq!(steps.len(), 3, "nothing else is done to them: {steps:?}");
    }

    #[test]
    fn a_nested_tag_is_renamed_by_its_own_name() {
        let steps = plan(&[tag("c", "places/Paris", 1, &["a"])], &[]);
        assert_eq!(steps, [Step::RenameTag { id: "c".into(), from: "places/Paris".into(), to: "paris".into(), pictures: 1 }]);
    }

    #[test]
    fn lower_case_names_need_nothing() {
        assert!(plan(&[tag("t", "photos", 1, &["a"])], &[album("a", "trip", 1, &["a"])]).is_empty());
    }
}
