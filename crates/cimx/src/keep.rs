//! The keeper: tags the library so the tree can place it. It adds tags, and takes off only a catch-all value (below);
//! it never deletes a picture.
//!
//! - A picture without any top folder's tag that is in a declared source album (a phone's system album) gets what that
//!   album signals: a category and level values (the phone's camera roll: photos; its screenshots: screenshots and the
//!   phone as device; a messenger's album: what came by it), or, for a received picture without a category, nothing:
//!   the classifier decides, whatever its metadata says.
//! - Otherwise, a picture in a placed album gets that album's place tags (a stray picture added to an album in the app).
//! - Otherwise, the first declared rule that matches it gives it its first tags (camera pictures, screenshots by name);
//!   failing that, a category the describing step's free classifying rules settle, when it is a top folder, is its tag.
//! - A rule declared `soft` is the last word only when the classifier is not sure: with a classifier at work, the
//!   picture waits for its answer (the classifier's category wins when it is sure, else the rule applies).
//! - A source album declared `fallback` says something only when nothing else does: no rule, no classifier answer (a
//!   picture still waiting for the classifier is not given its fallback yet).
//! - In a top folder declared `complete`, a picture missing a level's value gets it where the kind says how to read it
//!   from the picture itself (`derive`: its year, its month, its camera), else the kind's catch-all, so no level holds a
//!   picture back. A catch-all is not sticky: when a specific value of the level is there, the keeper takes the catch-all
//!   off, the one tag it ever removes.
//!
//! Albums made in the app need nothing: the tree places an album by its pictures. What the keeper cannot fix the
//! hunt lists.

use std::collections::{BTreeMap, BTreeSet};

use chrono::Datelike;

use crate::classify::Verdict;
use crate::declaration::{Declaration, Derive, Rule};
use crate::layout::{build, place_of, Picture, Library, Plan};

/// Whether a rule that says a picture is our own matches it (by name or by camera data).
fn is_ours_by_rule(declaration: &Declaration, picture: &Picture) -> bool {
    declaration.rules.iter().any(|rule| rule.ours && matches(rule, picture))
        || crate::describe::classify_rule(declaration, &picture.asset.original_file_name, picture.camera.as_deref()).is_some_and(|rule| rule.ours)
}

/// Whether a picture was received rather than made by us: it is in a source album declared `ours = false`, and no rule
/// declared `ours` matches it (a file named like our own camera's is ours, whatever album an app saved it into).
pub fn received(declaration: &Declaration, library: &Library, id: &str) -> bool {
    declaration
        .source_albums
        .iter()
        .filter(|source| source.ours == Some(false))
        .any(|source| library.albums.iter().any(|album| crate::case::same(&album.name, &source.album) && album.asset_ids.iter().any(|asset| asset == id)))
        && !library.pictures.get(id).is_some_and(|picture| is_ours_by_rule(declaration, picture))
}

/// The tags the keeper adds and the catch-alls it takes off, as a plan, with nothing waiting for the classifier.
pub fn plan(declaration: &Declaration, library: &Library) -> Plan {
    plan_with(declaration, library, &BTreeMap::new(), false)
}

/// The plan, given the classifier's kept verdicts. With `waiting`, a picture the classifier has not answered yet is left
/// for it (its soft rule and its fallback album come into play only once it has answered, unsure); without, the
/// classifier is taken to be absent, and the soft rules and the fallbacks place what is left.
pub fn plan_with(declaration: &Declaration, library: &Library, verdicts: &BTreeMap<String, Verdict>, waiting: bool) -> Plan {
    let layout = build(declaration, library);
    let top: Vec<&str> = declaration.folders.iter().map(|folder| folder.tag()).collect();
    // Each placed album's place tags, by album id: the folder its subfolder is listed in.
    let mut album_places: Vec<(String, Vec<String>)> = Vec::new();
    for (path, _) in layout.listings.iter().filter(|(path, _)| path.last().is_some_and(|part| part.starts_with("a:"))) {
        if let Some(place) = place_of(declaration, &path[..path.len() - 1]) {
            album_places.push((path.last().expect("checked")[2..].to_owned(), place.tags));
        }
    }
    album_places.sort();
    let question = declaration.describe.classifier.as_ref().map(|classifier| crate::describe::hash(&crate::classify::question(classifier).to_string()));
    let in_source = |source: &crate::declaration::SourceAlbum, id: &String| {
        library.albums.iter().any(|album| crate::case::same(&album.name, &source.album) && album.asset_ids.contains(id))
    };
    let mut plan = Plan::default();
    for (id, picture) in &library.pictures {
        let mut tags = picture.tags.clone();
        if !tags.iter().any(|tag| top.contains(&tag.as_str())) {
            // Where it came from first: the first declared source album it is in that says anything (a fallback says
            // something only at the end).
            let source = declaration.source_albums.iter().find(|source| !source.fallback && (source.category.is_some() || source.ours == Some(false)) && in_source(source, id));
            let in_album = library.albums.iter().filter(|album| album.asset_ids.contains(id)).find_map(|album| {
                album_places.iter().find(|(album_id, _)| *album_id == album.id).map(|(_, tags)| tags.clone())
            });
            match (source, in_album) {
                (Some(source), _) => {
                    // A received picture without a category is left to the classifier: no metadata rule applies.
                    tags.extend(source.category.iter().cloned());
                    tags.extend(source.tags.iter().cloned());
                }
                (None, Some(place)) => tags.extend(place),
                (None, None) => {
                    // The classifier's answer, when it is sure and the category may take this picture.
                    let verdict = verdicts.get(id).filter(|verdict| Some(&verdict.question) == question.as_ref());
                    let settled = verdict
                        .and_then(|verdict| crate::classify::settles(verdict, declaration, received(declaration, library, id)))
                        .filter(|category| top.contains(&category.as_str()));
                    let waits = waiting && question.is_some() && verdict.is_none();
                    // The free rules: the first keeper rule that matches, else the first classifying rule (when its
                    // category is a top folder).
                    let free: Option<(Vec<String>, bool)> = match declaration.rules.iter().find(|rule| matches(rule, picture)) {
                        Some(rule) => Some((rule.tags.clone(), rule.soft)),
                        None => crate::describe::classify_rule(declaration, &picture.asset.original_file_name, picture.camera.as_deref())
                            .filter(|rule| top.contains(&rule.category.as_str()))
                            .map(|rule| (vec![rule.category.clone()], rule.soft)),
                    };
                    match (free, settled) {
                        (Some((rule_tags, false)), _) => tags.extend(rule_tags),
                        (_, Some(category)) => {
                            tags.insert(category);
                        }
                        (Some(_), None) if waits => {}
                        (Some((rule_tags, true)), None) => tags.extend(rule_tags),
                        (None, None) if waits => {}
                        (None, None) => {
                            if let Some(source) = declaration.source_albums.iter().find(|source| source.fallback && in_source(source, id)) {
                                tags.extend(source.category.iter().cloned());
                                tags.extend(source.tags.iter().cloned());
                            }
                        }
                    }
                }
            }
        }
        // A picture already in a source album's category gets that source's level values too, should they be missing
        // (a write the Gallery lost, or a tag taken off by hand that the source still says).
        let said: Vec<String> = declaration
            .source_albums
            .iter()
            .filter(|source| !source.fallback && source.category.as_ref().is_some_and(|category| tags.contains(category)))
            .filter(|source| in_source(source, id))
            .flat_map(|source| source.tags.iter().cloned())
            .collect();
        tags.extend(said);
        complete(declaration, picture, &mut tags);
        for tag in tags.difference(&picture.tags) {
            plan.tag.entry(tag.clone()).or_default().insert(id.clone());
        }
        // The one tag the keeper takes off: a catch-all whose level now has a specific value.
        for tag in picture.tags.difference(&tags) {
            plan.untag.entry(tag.clone()).or_default().insert(id.clone());
        }
    }
    plan
}

fn matches(rule: &Rule, picture: &Picture) -> bool {
    let name = picture.asset.original_file_name.to_lowercase();
    let camera = rule.camera.is_none_or(|wanted| wanted == picture.camera.is_some());
    let prefix = rule.prefix.as_deref().is_none_or(|prefix| name.starts_with(&prefix.to_lowercase()));
    let contains = rule.name.as_deref().is_none_or(|part| name.contains(&part.to_lowercase()));
    camera && prefix && contains
}

/// Fill the levels of `complete` top folders the picture is in from what the picture says of itself, in order, and the
/// rest with the kind's catch-all; take a catch-all off where a specific value of the level is there.
fn complete(declaration: &Declaration, picture: &Picture, tags: &mut BTreeSet<String>) {
    let folders: Vec<_> = declaration.folders.iter().filter(|folder| folder.complete && tags.contains(folder.tag())).collect();
    for folder in folders {
        for kind_name in &folder.levels {
            let kind = &declaration.kinds[kind_name];
            let catchall = kind.catchall.as_deref();
            if kind.tags.iter().any(|value| tags.contains(value) && Some(value.as_str()) != catchall) {
                // A specific value is there: a catch-all must not stay beside it.
                if let Some(catchall) = catchall {
                    tags.remove(catchall);
                }
                continue;
            }
            let taken = picture.asset.local_capture_time;
            let value = match kind.derive {
                Some(Derive::Year) => Some(format!("{:04}", taken.year())),
                Some(Derive::Month) => Some(format!("{:02}", taken.month())),
                Some(Derive::Camera) => picture.camera.as_deref().and_then(|camera| {
                    let camera = camera.to_lowercase();
                    kind.cameras.iter().find(|(_, names)| names.iter().any(|name| camera.contains(&name.to_lowercase()))).map(|(tag, _)| tag.clone())
                }),
                None => None,
            };
            // A value the picture can now be read as replaces the catch-all it was given while it could not.
            if let Some(value) = value.filter(|value| kind.tags.contains(value) && Some(value.as_str()) != catchall) {
                tags.insert(value);
                if let Some(catchall) = catchall {
                    tags.remove(catchall);
                }
                continue;
            }
            if catchall.is_some_and(|catchall| tags.contains(catchall)) {
                continue;
            }
            // Levels are filled in order: in a strict tree one it cannot read ends it, so no picture is left with a
            // skipped level; in a skip tree it is passed over (photos: no theme, but its year). A level with a
            // catch-all never skips: that is what the catch-all is for.
            match catchall {
                Some(catchall) => {
                    tags.insert(catchall.to_owned());
                }
                None if folder.gaps == crate::declaration::GapMode::Skip => {}
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{AlbumInfo, Finding};
    use chrono::{NaiveDate, TimeZone, Utc};
    use immich_mount_core::model::Asset;

    const DECLARATION: &str = r#"
[kinds.device]
tags = ["phone", "laptop"]
derive = "camera"
cameras = { phone = ["Pixel"] }

[kinds.year]
tags = ["2025", "2026"]
derive = "year"

[kinds.month]
tags = ["01", "02", "03"]
derive = "month"

[[folders]]
name = "screenshots"
levels = ["device", "year", "month"]
complete = true

[[folders]]
name = "photos"
levels = ["year"]

[[rules]]
tags = ["screenshots"]
name = "screenshot"

[[rules]]
tags = ["photos"]
camera = true
"#;

    fn picture(id: &str, name: &str, camera: Option<&str>, tags: &[&str]) -> (String, Picture) {
        let local = NaiveDate::from_ymd_opt(2026, 3, 9).unwrap().and_hms_opt(10, 0, 0).unwrap();
        let asset = Asset {
            id: id.into(),
            original_file_name: name.into(),
            local_capture_time: local,
            captured_at: Utc.from_utc_datetime(&local),
            uploaded_at: Utc.from_utc_datetime(&local),
            size: Some(1),
            city: None,
            country: None,
        };
        (id.into(), Picture { asset, camera: camera.map(str::to_owned), tags: tags.iter().map(|tag| tag.to_string()).collect() })
    }

    fn tags_given(plan: &Plan, id: &str) -> Vec<String> {
        plan.tag.iter().filter(|(_, ids)| ids.contains(id)).map(|(tag, _)| tag.clone()).collect()
    }

    #[test]
    fn rules_tag_the_untagged_and_complete_folders_are_filled_from_the_picture() {
        let declaration = Declaration::parse(DECLARATION).unwrap();
        let library = Library {
            pictures: [
                picture("shot", "Screenshot_20260309.png", Some("Google Pixel 8"), &[]),
                picture("camera", "IMG_1.JPG", Some("Canon EOS"), &[]),
                picture("half", "x.png", None, &["screenshots", "laptop"]),
                picture("plain", "notes.png", None, &[]),
            ]
            .into_iter()
            .collect(),
            ..Library::default()
        };
        let plan = plan(&declaration, &library);
        assert_eq!(tags_given(&plan, "shot"), ["03", "2026", "phone", "screenshots"]);
        assert_eq!(tags_given(&plan, "camera"), ["photos"], "photos is not complete: no year added");
        assert_eq!(tags_given(&plan, "half"), ["03", "2026"], "the device stays as it is");
        assert!(tags_given(&plan, "plain").is_empty(), "no rule matches: the hunt lists it");
        assert!(plan.untag.is_empty() && plan.trash.is_empty(), "the keeper only adds tags");
        let after = build(&declaration, &plan.applied(&library));
        assert_eq!(after.paths_of("shot").len(), 1);
        assert!(after.findings.iter().all(|finding| !matches!(finding, Finding::Incomplete { .. })));
    }

    #[test]
    fn a_stray_picture_in_a_placed_album_gets_the_album_place_and_a_device_it_cannot_read_is_listed() {
        let declaration = Declaration::parse(DECLARATION).unwrap();
        let album = AlbumInfo { id: "trip".into(), name: "Trip".into(), created_at: Utc::now(), foreign_owner: None, asset_ids: vec!["placed".into(), "stray".into()] };
        let library = Library {
            pictures: [picture("placed", "a.jpg", None, &["photos", "2026"]), picture("stray", "b.jpg", None, &[]), picture("noname", "c.png", None, &["screenshots"])]
                .into_iter()
                .collect(),
            albums: vec![album],
            ..Library::default()
        };
        let plan = plan(&declaration, &library);
        assert_eq!(tags_given(&plan, "stray"), ["2026", "photos"]);
        let after = build(&declaration, &plan.applied(&library));
        assert!(after.findings.contains(&Finding::Incomplete {
            asset_id: "noname".into(),
            file_name: "c.png".into(),
            folder: "screenshots".into(),
            missing: "device".into()
        }));
    }

    #[test]
    fn a_camera_less_flyer_classified_ephemera_is_placed_under_its_year() {
        let declaration = Declaration::parse(include_str!("../tests/example.toml")).unwrap();
        let library = Library { pictures: [picture("flyer", "Flyer_spring_party.png", None, &[])].into_iter().collect(), ..Library::default() };
        let plan = plan(&declaration, &library);
        assert_eq!(tags_given(&plan, "flyer"), ["2026", "ephemera"], "the category's tag, and the year from the picture's date");
        let after = build(&declaration, &plan.applied(&library));
        assert_eq!(after.paths_of("flyer"), [vec!["f:ephemera".to_owned(), "t:2026".to_owned()]]);
        assert!(after.findings.iter().any(|finding| matches!(finding, Finding::Incomplete { missing, .. } if missing == "occasion")), "the occasion is left to describing");
    }

    #[test]
    fn a_skip_tree_declared_complete_gets_the_levels_it_can_read() {
        let declaration = Declaration::parse(
            "[kinds.theme]\ntags = [\"travel\"]\n[kinds.year]\ntags = [\"2026\"]\nderive = \"year\"\n\
             [[folders]]\nname = \"photos\"\nlevels = [\"theme\", \"year\"]\ngaps = \"skip\"\ncomplete = true\n",
        )
        .unwrap();
        let library = Library { pictures: [picture("photo", "IMG_1.JPG", Some("Phone"), &["photos"])].into_iter().collect(), ..Library::default() };
        let plan = plan(&declaration, &library);
        assert_eq!(tags_given(&plan, "photo"), ["2026"]);
        let after = build(&declaration, &plan.applied(&library));
        assert_eq!(after.paths_of("photo"), [vec!["f:photos".to_owned(), "t:2026".to_owned()]]);
        assert!(after.findings.is_empty(), "a skip tree is never incomplete: {:?}", after.findings);
    }

    const SOURCES: &str = r#"
[kinds.device]
tags = ["phone"]
[kinds.app]
tags = ["whatsapp"]
[kinds.year]
tags = ["2026"]
derive = "year"
[kinds.month]
tags = ["03"]
derive = "month"
[[folders]]
name = "photos"
levels = ["year"]
complete = true
[[folders]]
name = "screenshots"
levels = ["device", "year", "month"]
complete = true
[[folders]]
name = "chat"
levels = ["app", "year", "month"]
complete = true
[[rules]]
tags = ["photos"]
camera = true
[[source_albums]]
album = "WhatsApp"
category = "chat"
tags = ["whatsapp"]
ours = false
[[source_albums]]
album = "Captured by Me"
category = "photos"
[[source_albums]]
album = "Screenshots"
category = "screenshots"
tags = ["phone"]
[[source_albums]]
album = "Recently Saved"
ours = false
[[source_albums]]
album = "Recents"
"#;

    fn system_album(name: &str, members: &[&str]) -> AlbumInfo {
        AlbumInfo { id: name.to_lowercase(), name: name.into(), created_at: Utc::now(), foreign_owner: None, asset_ids: members.iter().map(|id| id.to_string()).collect() }
    }

    #[test]
    fn source_albums_say_where_a_picture_came_from_before_its_metadata_does() {
        let declaration = Declaration::parse(SOURCES).unwrap();
        let everyone = ["chat", "ours", "shot", "saved", "plain", "lost"];
        let library = Library {
            pictures: [
                picture("chat", "IMG_1.jpg", Some("Some Camera"), &[]),
                picture("ours", "camphoto_123.jpg", None, &[]),
                picture("shot", "IMG_2.PNG", None, &[]),
                picture("saved", "IMG_3.JPG", Some("Some Camera"), &[]),
                picture("plain", "IMG_4.JPG", Some("Some Camera"), &[]),
                picture("lost", "IMG_5.jpg", None, &["chat", "2026", "03"]),
            ]
            .into_iter()
            .collect(),
            albums: vec![
                system_album("WhatsApp", &["chat", "lost"]),
                system_album("Captured by Me", &["ours"]),
                system_album("Screenshots", &["shot"]),
                system_album("Recently Saved", &["saved"]),
                system_album("Recents", &everyone),
            ],
            ..Library::default()
        };
        let plan = plan(&declaration, &library);
        assert_eq!(tags_given(&plan, "chat"), ["03", "2026", "chat", "whatsapp"], "received, though it has camera data: chat/whatsapp/2026/03");
        assert_eq!(tags_given(&plan, "ours"), ["2026", "photos"], "ours, though it has none");
        assert_eq!(tags_given(&plan, "shot"), ["03", "2026", "phone", "screenshots"]);
        assert!(tags_given(&plan, "saved").is_empty(), "saved, not ours: left to the classifier, not to the camera rule");
        assert_eq!(tags_given(&plan, "plain"), ["2026", "photos"], "in no signalling album: the camera rule");
        assert_eq!(tags_given(&plan, "lost"), ["whatsapp"], "a level value the source says, lost or taken off, comes back");
        let after = build(&declaration, &plan.applied(&library));
        assert!(after.listings.values().all(|listing| listing.folders.iter().all(|folder| !folder.key.starts_with("a:"))), "source albums are never folders");
        assert!(after.findings.iter().all(|finding| !matches!(finding, Finding::AlbumUnplaced { .. } | Finding::AlbumStretches { .. })), "nor findings");
        assert_eq!(after.paths_of("shot"), [vec!["f:screenshots".to_owned(), "t:phone".to_owned(), "t:2026".to_owned(), "t:03".to_owned()]]);
    }

    /// The picture rules of the case study: a fallback album, rules declared `ours` and `soft`, catch-alls, a classifier.
    const RULES: &str = r#"
[kinds.theme]
tags = ["records", "things", "other"]
catchall = "other"
[kinds.year]
tags = ["2025", "2026"]
derive = "year"
[kinds.occasion]
tags = ["jobs", "various"]
catchall = "various"
[kinds.device]
tags = ["iphone", "unknown"]
derive = "camera"
cameras = { iphone = ["iPhone"] }
catchall = "unknown"
[kinds.field]
tags = ["general"]
catchall = "general"

[[folders]]
name = "photos"
levels = ["theme", "year"]
gaps = "skip"
complete = true
ours_only = true
[[folders]]
name = "ephemera"
levels = ["year", "occasion"]
complete = true
[[folders]]
name = "screenshots"
levels = ["device", "year"]
complete = true
[[folders]]
name = "inspirations"
levels = ["field", "year"]
complete = true

[[source_albums]]
album = "Recently Saved"
category = "inspirations"
ours = false
fallback = true
[[source_albums]]
album = "Captured by Me"
category = "photos"

[[rules]]
tags = ["screenshots", "iphone"]
prefix = "img_"
name = ".png"

[[describe.classify]]
category = "photos"
prefix = "camphoto_"
ours = true
soft = true
[[describe.classify]]
category = "photos"
camera = true
ours = true
soft = true

[describe.classifier]
threshold = 0.5
[describe.classifier.categories]
photos = "a photo taken with a camera"
ephemera = "a printed notice"
inspirations = "a picture kept as a reference"
"#;

    fn verdict(declaration: &Declaration, category: &str, probability: f64) -> Verdict {
        let classifier = declaration.describe.classifier.as_ref().unwrap();
        Verdict {
            category: category.to_owned(),
            probability,
            probabilities: [(category.to_owned(), probability)].into_iter().collect(),
            settled: probability >= classifier.threshold,
            question: crate::describe::hash(&crate::classify::question(classifier).to_string()),
            neurons: 2.6,
        }
    }

    fn saved(ids: &[&str]) -> Vec<AlbumInfo> {
        vec![system_album("Recently Saved", ids)]
    }

    fn after(declaration: &Declaration, library: &Library, plan: &Plan) -> Library {
        let _ = declaration;
        plan.applied(library)
    }

    #[test]
    fn a_fallback_album_places_what_nothing_else_does_but_only_once_the_classifier_has_answered() {
        let declaration = Declaration::parse(RULES).unwrap();
        let library = Library {
            pictures: [
                picture("plain", "IMG_9.JPG", None, &[]),
                picture("sure", "IMG_10.JPG", None, &[]),
                picture("unsure", "IMG_11.JPG", None, &[]),
                picture("mine", "IMG_12.JPG", None, &[]),
            ]
            .into_iter()
            .collect(),
            albums: saved(&["plain", "sure", "unsure", "mine"]),
            ..Library::default()
        };
        let verdicts: BTreeMap<String, Verdict> = [
            ("sure".to_owned(), verdict(&declaration, "ephemera", 0.9)),
            ("unsure".to_owned(), verdict(&declaration, "ephemera", 0.3)),
            // A received picture never takes a folder of our own pictures only: the classifier's answer settles nothing.
            ("mine".to_owned(), verdict(&declaration, "photos", 0.95)),
        ]
        .into_iter()
        .collect();
        let waiting = plan_with(&declaration, &library, &verdicts, true);
        assert!(tags_given(&waiting, "plain").is_empty(), "the classifier was not asked yet: it waits, the fallback is not used");
        assert!(tags_given(&waiting, "sure").contains(&"ephemera".to_owned()), "the classifier is sure: its category");
        assert!(!tags_given(&waiting, "sure").contains(&"inspirations".to_owned()));
        assert!(tags_given(&waiting, "unsure").contains(&"inspirations".to_owned()), "answered and unsure: the fallback album's category");
        assert!(tags_given(&waiting, "mine").contains(&"inspirations".to_owned()), "received, so never in photos: the fallback");
        let alone = plan_with(&declaration, &library, &BTreeMap::new(), false);
        assert!(tags_given(&alone, "plain").contains(&"inspirations".to_owned()), "no classifier at work: the fallback places it at once");
        let after = build(&declaration, &after(&declaration, &library, &alone));
        assert!(after.findings.iter().all(|finding| !matches!(finding, Finding::Untagged { .. } | Finding::Gap { .. } | Finding::Incomplete { .. })), "{:?}", after.findings);
    }

    #[test]
    fn a_rule_declared_ours_frees_a_saved_picture_and_a_sure_classifier_overrules_a_soft_rule() {
        let declaration = Declaration::parse(RULES).unwrap();
        let library = Library {
            pictures: [
                picture("fresh", "camphoto_1.jpg", None, &[]),
                picture("photo", "camphoto_2.jpg", None, &[]),
                picture("flyer", "camphoto_3.jpg", None, &[]),
                picture("doubt", "camphoto_4.jpg", None, &[]),
                picture("lens", "IMG_5.JPG", Some("Apple iPhone 15"), &[]),
            ]
            .into_iter()
            .collect(),
            albums: saved(&["fresh", "photo", "flyer", "doubt", "lens"]),
            ..Library::default()
        };
        assert!(!received(&declaration, &library, "fresh"), "a camphoto_ file in an app's album is ours: the rule says so");
        assert!(!received(&declaration, &library, "lens"), "so is a file with camera data");
        let verdicts: BTreeMap<String, Verdict> = [
            ("photo".to_owned(), verdict(&declaration, "photos", 0.8)),
            ("flyer".to_owned(), verdict(&declaration, "ephemera", 0.9)),
            ("doubt".to_owned(), verdict(&declaration, "ephemera", 0.4)),
        ]
        .into_iter()
        .collect();
        let plan = plan_with(&declaration, &library, &verdicts, true);
        assert!(tags_given(&plan, "fresh").is_empty(), "a soft rule waits for the classifier's answer");
        assert_eq!(tags_given(&plan, "photo"), ["2026", "other", "photos"], "the classifier agrees: photos, its year, the theme's catch-all");
        assert_eq!(tags_given(&plan, "flyer"), ["2026", "ephemera", "various"], "the classifier is sure it is a notice: it overrules the rule");
        assert_eq!(tags_given(&plan, "doubt"), ["2026", "other", "photos"], "the classifier is unsure: the soft rule stands");
        let alone = plan_with(&declaration, &library, &BTreeMap::new(), false);
        assert_eq!(tags_given(&alone, "fresh"), ["2026", "other", "photos"], "no classifier at work: the rule applies at once");
        assert_eq!(tags_given(&alone, "lens"), ["2026", "other", "photos"], "own camera data");
        // The hard rule: an iPhone screenshot by its name, with the phone as its device and the catch-alls of nothing.
        let shots = Library { pictures: [picture("shot", "IMG_0003.PNG", None, &[])].into_iter().collect(), albums: saved(&["shot"]), ..Library::default() };
        assert_eq!(tags_given(&plan_with(&declaration, &shots, &BTreeMap::new(), true), "shot"), ["2026", "iphone", "screenshots"], "a hard rule never waits");
    }

    #[test]
    fn a_catchall_is_applied_last_taken_off_when_a_specific_value_arrives_and_never_sticks() {
        let declaration = Declaration::parse(RULES).unwrap();
        // A photo no theme described yet: the catch-all and its year.
        let mut library = Library { pictures: [picture("p", "a.jpg", None, &["photos"])].into_iter().collect(), ..Library::default() };
        let first = plan(&declaration, &library);
        assert_eq!(tags_given(&first, "p"), ["2026", "other"]);
        assert!(first.untag.is_empty());
        library = first.applied(&library);
        assert_eq!(plan(&declaration, &library), Plan::default(), "nothing more to do: the pass is idempotent");
        // The describing step gives the specific theme: the catch-all goes, and the picture shows once.
        library.pictures.get_mut("p").unwrap().tags.insert("records".to_owned());
        let second = plan(&declaration, &library);
        assert_eq!(second.untag, [("other".to_owned(), ["p".to_owned()].into_iter().collect())].into_iter().collect::<BTreeMap<_, BTreeSet<_>>>());
        assert!(second.tag.is_empty());
        let layout = build(&declaration, &second.applied(&library));
        assert_eq!(layout.paths_of("p"), [vec!["f:photos".to_owned(), "t:records".to_owned(), "t:2026".to_owned()]], "shown under records only, not under other too");
        // A level readable later replaces what it was given while it could not be read (the camera appears).
        let mut shot = picture("s", "x.png", None, &["screenshots"]);
        let early = plan(&declaration, &Library { pictures: [shot.clone()].into_iter().collect(), ..Library::default() });
        assert_eq!(tags_given(&early, "s"), ["2026", "unknown"]);
        shot.1.tags.extend(["unknown".to_owned(), "2026".to_owned()]);
        shot.1.camera = Some("Apple iPhone 15".to_owned());
        let later = plan(&declaration, &Library { pictures: [shot].into_iter().collect(), ..Library::default() });
        assert_eq!(tags_given(&later, "s"), ["iphone"]);
        assert!(later.untag.contains_key("unknown"));
        // A folder with no value to read at any level is complete at once.
        let art = Library { pictures: [picture("i", "b.jpg", None, &["inspirations"])].into_iter().collect(), ..Library::default() };
        assert_eq!(tags_given(&plan(&declaration, &art), "i"), ["2026", "general"]);
    }

    #[test]
    fn the_keeper_applies_a_sure_verdict_and_counts_what_no_folder_shows() {
        let declaration = Declaration::parse(RULES).unwrap();
        let library = Library { pictures: [picture("n", "notes.png", None, &[])].into_iter().collect(), ..Library::default() };
        let verdicts: BTreeMap<String, Verdict> = [("n".to_owned(), verdict(&declaration, "ephemera", 0.7))].into_iter().collect();
        let plan = plan_with(&declaration, &library, &verdicts, true);
        assert_eq!(tags_given(&plan, "n"), ["2026", "ephemera", "various"]);
        assert_eq!(unplaced_in(&build(&declaration, &library), &library), 1);
        let placed = plan.applied(&library);
        assert_eq!(unplaced_in(&build(&declaration, &placed), &placed), 0);
        // A verdict of another question does not count: the declaration changed since it was given.
        let mut stale = verdicts;
        stale.get_mut("n").unwrap().question = "another question".into();
        assert!(tags_given(&plan_with(&declaration, &library, &stale, true), "n").is_empty(), "the picture waits for the new question's answer");
    }

    #[tokio::test]
    async fn one_helper_keeps_both_trees_with_one_state_and_one_ledger() {
        crate::logging::init();
        log::set_max_level(log::LevelFilter::Info);
        let (server, _) = crate::gallery::tests::fake_gallery().await;
        let base = std::env::temp_dir().join(format!("cimx-keep-two-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let images = Declaration::parse("[[folders]]\nname = \"photoshelf\"\n").unwrap();
        let videos = Declaration::parse("media = \"video\"\n[[folders]]\nname = \"clipshelf\"\n").unwrap();
        let endpoints = crate::describe::Endpoints { order: Vec::new(), local: None, workers: None };
        let describer = std::sync::Arc::new(Describer { state: base.clone(), endpoints });
        let client = immich_api::Client::new(&server, None, "cimx-tests").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let helper = tokio::spawn(serve(listener, client, vec![images, videos], std::time::Duration::from_millis(300), Some(describer), None, false));
        tokio::time::timeout(std::time::Duration::from_secs(60), helper).await.expect("it ends once idle").unwrap();
        let lines = crate::logging::captured::lines();
        let pass = |folder: &str| lines.iter().any(|line| line.starts_with("info keeper pass: ") && line.contains(&format!("\"{folder}\":")));
        assert!(pass("photoshelf") && pass("clipshelf"), "one pass for each tree: {lines:?}");
        let text = std::fs::read_to_string(base.join("cimx.prom")).expect("one state file for the one ledger");
        assert!(text.contains("cimx_describe_units_ceiling 2000"), "{text}");
    }

    #[tokio::test]
    async fn the_helper_answers_each_request_at_once_and_ends_when_idle() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        // Nothing answers on port 9: the passes (the case guard among them) fail at once, which the helper logs and survives.
        let client = immich_api::Client::new("http://127.0.0.1:9", None, "cimx-tests").unwrap();
        let helper = tokio::spawn(serve(listener, client, vec![Declaration::parse(DECLARATION).unwrap()], std::time::Duration::from_millis(300), None, None, true));
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        stream.write_all(b"POST / HTTP/1.1\r\nHost: keeper\r\nContent-Length: 2\r\n\r\n{}").await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 202"), "{answer}");
        tokio::time::timeout(std::time::Duration::from_secs(60), helper).await.expect("it ends once idle").unwrap();
    }

    #[tokio::test]
    async fn the_helper_writes_its_state_for_the_reporter_after_a_pass() {
        let base = std::env::temp_dir().join(format!("cimx-keep-prom-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (describing, renames) = (base.join("describing"), base.join("renames-state"));
        std::fs::create_dir_all(&describing).unwrap();
        std::fs::create_dir_all(renames.join("renames")).unwrap();
        // 42 units used today, and one rename a stop left unfinished.
        crate::meter::Meter::new(&describing, 2000.0).reserve("earlier", 42.0).unwrap().unwrap();
        let journal = crate::rename::Journal {
            old_id: "old".into(),
            new_name: "new.jpg".into(),
            step: crate::rename::Step::Recorded,
            snapshot: crate::rename::Snapshot::default(),
            new_id: None,
        };
        std::fs::write(renames.join("renames/old.json"), serde_json::to_vec(&journal).unwrap()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // Nothing answers on port 9: the pass fails at once, and the state is written all the same.
        let client = immich_api::Client::new("http://127.0.0.1:9", None, "cimx-tests")
            .unwrap()
            .with_retry_policy(immich_api::RetryPolicy { max_retries: 0, ..immich_api::RetryPolicy::default() });
        let endpoints = crate::describe::Endpoints { order: Vec::new(), local: None, workers: None };
        let describer = std::sync::Arc::new(Describer { state: describing.clone(), endpoints });
        let helper = tokio::spawn(serve(listener, client, vec![Declaration::parse(DECLARATION).unwrap()], std::time::Duration::from_millis(300), Some(describer), Some(renames), false));
        tokio::time::timeout(std::time::Duration::from_secs(60), helper).await.expect("it ends once idle").unwrap();
        let text = std::fs::read_to_string(describing.join("cimx.prom")).expect("the pass wrote its state");
        for sample in ["cimx_describe_units_used 42", "cimx_describe_units_ceiling 2000", "cimx_renames_in_flight 1"] {
            assert!(text.lines().any(|line| line == sample), "{sample} is missing from:\n{text}");
        }
        assert!(!text.contains("cimx_outbox") && !text.contains("cimx_drive"), "the helper writes only what it knows");
    }
}

/// What a pass of the keeper did and left.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Pass {
    /// Pictures that got tags.
    pub pictures_tagged: usize,
    /// Tags put on, counted per picture.
    pub tags_added: usize,
    /// The hunt's counts by fault after the pass.
    pub left: std::collections::BTreeMap<String, usize>,
    /// Per tag, how many pictures get it.
    pub added: std::collections::BTreeMap<String, usize>,
    /// Per catch-all tag, how many pictures lose it because a specific value of its level arrived.
    pub removed: std::collections::BTreeMap<String, usize>,
    /// Per top folder, how many pictures show in it (or below it) after the pass.
    pub folders: std::collections::BTreeMap<String, usize>,
    /// Pictures that show in no folder at all after the pass.
    pub unplaced: usize,
    /// Of those, the pictures that wait for the classifier's answer (it was not asked yet), counted only in a dry run.
    pub waiting_for_classifier: usize,
    /// Whether the tags were put on (`false`: a dry run).
    pub applied: bool,
}

/// How many of the library's pictures show in no folder of the layout.
fn unplaced_in(layout: &crate::layout::Layout, library: &Library) -> usize {
    let shown: BTreeSet<&String> = layout.listings.values().flat_map(|listing| listing.assets.iter()).collect();
    library.pictures.keys().filter(|id| !shown.contains(id)).count()
}

/// One pass: read the whole library, add the tags of the plan and take off the catch-alls it replaces (unless `apply`
/// is false: a dry run, which writes nothing), count what is left. With the classifier's state folder, its kept verdicts
/// count and a picture it has not answered yet waits for it; without, nothing waits (the dry run's worst case: the
/// classifier is taken to be unsure of everything, so the soft rules and the fallbacks place what is left).
pub async fn pass(client: &immich_api::Client, declaration: &Declaration, apply: bool, classified: Option<&std::path::Path>) -> Result<Pass, immich_api::ApiError> {
    let library = crate::gallery::read_library(client, declaration.media, true).await?;
    let verdicts = classified.map(crate::classify::verdicts).unwrap_or_default();
    let waiting = classified.is_some() && declaration.describe.classifier.is_some();
    let plan = plan_with(declaration, &library, &verdicts, waiting);
    if apply && !plan.is_empty() {
        crate::gallery::wait_for_metadata(client, std::time::Duration::from_secs(120)).await;
        crate::gallery::add_tags(client, &plan).await?;
        crate::gallery::remove_tags(client, &plan).await?;
    }
    let after_library = plan.applied(&library);
    let after = build(declaration, &after_library);
    let pictures: BTreeSet<&String> = plan.tag.values().flatten().collect();
    let unplaced = unplaced_in(&after, &after_library);
    let waiting_for_classifier = if !apply && !waiting && declaration.describe.classifier.is_some() {
        let held = plan_with(declaration, &library, &verdicts, true).applied(&library);
        unplaced_in(&build(declaration, &held), &held).saturating_sub(unplaced)
    } else {
        0
    };
    Ok(Pass {
        pictures_tagged: pictures.len(),
        tags_added: plan.tag.values().map(BTreeSet::len).sum(),
        left: crate::status::hunt_counts(&after.findings),
        added: plan.tag.iter().map(|(tag, ids)| (tag.clone(), ids.len())).collect(),
        removed: plan.untag.iter().map(|(tag, ids)| (tag.clone(), ids.len())).collect(),
        folders: declaration
            .folders
            .iter()
            .map(|folder| (folder.name.clone(), crate::layout::pictures_under(&after, &[crate::layout::top_key(folder)]).len()))
            .collect(),
        unplaced,
        waiting_for_classifier,
        applied: apply,
    })
}

/// The describing that follows each keeper pass: the state folder (meter, verdicts, what was described) and the
/// endpoints, as `cimx describe --apply` has them.
pub struct Describer {
    pub state: std::path::PathBuf,
    pub endpoints: crate::describe::Endpoints,
}

/// The least room left on the day's meter worth a describing pass (about one picture).
const ROOM: f64 = 15.0;

/// A describing pass after a keeper pass: when the day's meter has room, every waiting picture, newest first, until
/// the meter is full (the rest waits for a wake after the day turns). Returns how many pictures were described.
pub async fn describe_pass(client: &immich_api::Client, declaration: &Declaration, describer: &Describer) -> anyhow::Result<usize> {
    let meter = crate::meter::Meter::new(&describer.state, f64::from(declaration.describe.neurons_per_day));
    if meter.ceiling() - meter.used_today() < ROOM {
        return Ok(0);
    }
    let selection = crate::describe::Selection { limit: usize::MAX, ..Default::default() };
    let run = crate::describe::run(client, declaration, &describer.state, &selection, &describer.endpoints, crate::describe::Mode::Apply).await?;
    let described = run.items.iter().filter(|item| item.status == "ok").count();
    // What room the meter has left goes to the level values of pictures described before the levels were declared.
    if meter.ceiling() - meter.used_today() < ROOM {
        return Ok(described);
    }
    let levels = crate::describe::levels_run(client, declaration, &describer.state, usize::MAX, &describer.endpoints, crate::describe::Mode::Apply).await?;
    Ok(described + levels.items.iter().filter(|item| item.status == "ok").count())
}

/// The keeper as a socket-started helper (for one declaration or several: one keeper, one ledger, one state): every HTTP request on `listener` (the Gallery's workflow webhook, or anyone
/// on the network the socket is bound to) asks for a pass and is answered `202` at once; requests during a pass make one
/// more pass after it. With a describer, each keeper pass is followed by a describing pass under the daily meter. It
/// ends after `idle` without a request and without a pass, so it holds nothing while unused; there is no timer: a day
/// without any event leaves the backlog waiting until the next one.
///
/// With a rename state folder, `POST /rename` with `{"id": ..., "name": ...}` renames a picture for real
/// ([`crate::rename`]): the preflight is answered at once (`202` accepted, `409` with the reason when something would be
/// lost), the rename runs after it, one at a time; every wake first resumes the renames a stop left unfinished.
///
/// With a describer, `cimx.prom` in its state folder holds the state for the reporter after each pass: the day's units
/// used against the ceiling, and the renames not finished.
pub async fn serve(
    listener: tokio::net::TcpListener,
    client: immich_api::Client,
    declarations: Vec<Declaration>,
    idle: std::time::Duration,
    describer: Option<std::sync::Arc<Describer>>,
    renames: Option<std::path::PathBuf>,
    case: bool,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let wanted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut running: Option<tokio::task::JoinHandle<()>> = None;
    let one_at_a_time = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    loop {
        if running.as_ref().is_none_or(|task| task.is_finished()) && wanted.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let (client, declarations, describer, renames, lock) = (client.clone(), declarations.clone(), describer.clone(), renames.clone(), one_at_a_time.clone());
            running = Some(tokio::spawn(async move {
                if let Some(state) = &renames {
                    let _held = lock.lock().await;
                    for journal in crate::rename::unfinished(state) {
                        match crate::rename::rename(&client, state, &journal.old_id, &journal.new_name, crate::rename::Options::default()).await {
                            Ok(new_id) => log::info!("rename resumed: {} -> {new_id} ({})", journal.old_id, journal.new_name),
                            Err(error) => log::warn!("rename of {} not finished: {error}", journal.old_id),
                        }
                    }
                }
                if case {
                    match crate::case::guard(&client).await {
                        Ok(lines) => lines.iter().for_each(|line| log::info!("case: {line}")),
                        Err(error) => log::warn!("case pass failed: {error}"),
                    }
                }
                for declaration in &declarations {
                    match pass(&client, declaration, true, describer.as_ref().map(|describer| describer.state.as_path())).await {
                        Ok(done) => log::info!("keeper pass: {}", serde_json::to_string(&done).unwrap_or_default()),
                        Err(error) => log::warn!("keeper pass failed: {error}"),
                    }
                    if let Some(describer) = &describer {
                        match describe_pass(&client, declaration, describer).await {
                            Ok(described) => log::info!("describing pass: {described} described"),
                            Err(error) => log::warn!("describing pass failed: {error}"),
                        }
                        // Machine names applied to the files, where renames are on and share the describing state.
                        if renames.as_deref() == Some(describer.state.as_path()) {
                            let _held = lock.lock().await;
                            match crate::filenames::plan(&client, declaration, &describer.state).await {
                                Ok(planned) => {
                                    let done = crate::filenames::apply(&client, &describer.state, &planned).await;
                                    log::info!("names: {} of {} files renamed", done.iter().filter(|(_, result)| result.is_ok()).count(), done.len());
                                }
                                Err(error) => log::warn!("names: {error}"),
                            }
                        }
                        // Adopted theme values (declared by a person) given to the pictures described since.
                        if declaration.themes.iter().any(|themes| declaration.kinds.get(&themes.kind).is_some_and(|kind| !kind.tags.is_empty())) {
                            match crate::gallery::read_library(&client, declaration.media, false).await {
                                Ok(library) => {
                                    for themes in &declaration.themes {
                                        match crate::themes::adopt(&client, declaration, &library, &describer.state, themes, true).await {
                                            Ok(adopted) => log::info!("themes: {} pictures of {} given a {}", adopted.tag.values().map(BTreeSet::len).sum::<usize>(), themes.folder, themes.kind),
                                            Err(error) => log::warn!("themes of {}: {error}", themes.folder),
                                        }
                                    }
                                }
                                Err(error) => log::warn!("themes: {error}"),
                            }
                        }
                    }
                }
                // The state for the reporter, as the passes left it: one ledger, so one ceiling.
                if let (Some(describer), Some(first)) = (&describer, declarations.first()) {
                    let status = crate::status::describing(&describer.state, f64::from(first.describe.neurons_per_day), renames.as_deref());
                    if let Err(error) = crate::status::write_prometheus(&describer.state, &status) {
                        log::warn!("could not write {} in {}: {error}", crate::status::PROMETHEUS_FILE, describer.state.display());
                    }
                }
            }));
        }
        let busy = running.as_ref().is_some_and(|task| !task.is_finished());
        // While a pass runs, look again soon, so a request that came during it gets its pass.
        // `idle` zero: never end (a long-running service, where nothing starts it on demand).
        let wait = if busy { std::time::Duration::from_secs(1) } else if idle.is_zero() { std::time::Duration::from_secs(3600) } else { idle };
        match tokio::time::timeout(wait, listener.accept()).await {
            Ok(Ok((mut stream, _))) => {
                wanted.store(true, std::sync::atomic::Ordering::SeqCst);
                let (client, renames, lock) = (client.clone(), renames.clone(), one_at_a_time.clone());
                tokio::spawn(async move {
                    let mut buffer = vec![0u8; 65536];
                    let mut read = 0;
                    // The request is read up to its headers' end (and, for a rename, its body); an event's body is not
                    // needed.
                    let mut end = None;
                    while read < buffer.len() {
                        match tokio::time::timeout(std::time::Duration::from_secs(5), stream.read(&mut buffer[read..])).await {
                            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                            Ok(Ok(count)) => read += count,
                        }
                        if end.is_none() {
                            end = buffer[..read].windows(4).position(|window| window == b"\r\n\r\n").map(|at| at + 4);
                        }
                        if let Some(end) = end {
                            if !buffer.starts_with(b"POST /rename") || read >= end + content_length(&buffer[..end]) {
                                break;
                            }
                        }
                    }
                    let answer = match (buffer.starts_with(b"POST /rename"), &renames, end) {
                        (true, Some(state), Some(end)) => rename_request(&client, state, &lock, &buffer[end..read]).await,
                        (true, _, _) => refusal(404, "this helper does not rename"),
                        _ => (202, String::new()),
                    };
                    let reason = match answer.0 {
                        202 => "Accepted",
                        404 => "Not Found",
                        409 => "Conflict",
                        _ => "Bad Request",
                    };
                    let head = format!("HTTP/1.1 {} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", answer.0, answer.1.len());
                    let _ = stream.write_all(format!("{head}{}", answer.1).as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
            Ok(Err(error)) => log::warn!("keeper: accept failed: {error}"),
            Err(_) if busy || idle.is_zero() || wanted.load(std::sync::atomic::Ordering::SeqCst) => {}
            Err(_) => return,
        }
    }
}

/// The listening socket systemd passed (`LISTEN_FDS`, for this process), if any.
fn content_length(head: &[u8]) -> usize {
    String::from_utf8_lossy(head)
        .lines()
        .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").and_then(|value| value.trim().parse().ok()))
        .unwrap_or(0)
}

/// A rename the helper refuses: logged with the reason, and the answer the asker gets.
fn refusal(code: u16, reason: &str) -> (u16, String) {
    log::warn!("rename refused: {reason}");
    (code, serde_json::json!({ "refused": reason }).to_string())
}

/// A rename asked for over the socket: the preflight answered now, the rename run after it.
async fn rename_request(client: &immich_api::Client, state: &std::path::Path, lock: &std::sync::Arc<tokio::sync::Mutex<()>>, body: &[u8]) -> (u16, String) {
    let Ok(asked) = serde_json::from_slice::<serde_json::Value>(body) else { return refusal(400, "the body is no JSON") };
    let (Some(id), Some(name)) = (asked["id"].as_str().map(str::to_owned), asked["name"].as_str().map(str::to_owned)) else {
        return refusal(400, "id and name are needed");
    };
    let refused = |code: u16, reason: String| refusal(code, &format!("{id} to {name}: {reason}"));
    match tokio::time::timeout(std::time::Duration::from_secs(30), crate::rename::preflight(client, &id, &name)).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(refusal))) => return refused(409, refusal.0),
        Ok(Err(error)) => return refused(409, format!("the preflight failed: {error}")),
        Err(_) => return refused(409, "the preflight took too long".to_owned()),
    }
    let (client, state, lock) = (client.clone(), state.to_owned(), lock.clone());
    tokio::spawn(async move {
        let _held = lock.lock().await;
        match crate::rename::rename(&client, &state, &id, &name, crate::rename::Options::default()).await {
            Ok(new_id) => log::info!("renamed {id} -> {new_id} ({name})"),
            Err(error) => log::warn!("rename of {id} not finished: {error}"),
        }
    });
    (202, "{\"accepted\":true}".to_owned())
}

pub fn socket_from_systemd() -> Option<std::net::TcpListener> {
    let for_us = std::env::var("LISTEN_PID").ok()?.parse::<u32>().ok()? == std::process::id();
    let count: u32 = std::env::var("LISTEN_FDS").ok()?.parse().ok()?;
    if !for_us || count < 1 {
        return None;
    }
    use std::os::fd::FromRawFd;
    // SAFETY: systemd hands the first passed socket over as descriptor 3, open and owned by this process alone.
    Some(unsafe { std::net::TcpListener::from_raw_fd(3) })
}

#[cfg(test)]
mod refusals {
    #[tokio::test]
    async fn a_refused_rename_leaves_a_log_line_with_the_reason() {
        crate::logging::init();
        let client = immich_api::Client::new("http://127.0.0.1:9", Some(immich_api::Credential::ApiKey("unused".into())), "cimx-tests").unwrap();
        let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        let (code, body) = super::rename_request(&client, std::path::Path::new("unused"), &lock, b"not json").await;
        assert_eq!(code, 400);
        assert_eq!(body, r#"{"refused":"the body is no JSON"}"#);
        assert!(crate::logging::captured::lines().iter().any(|line| line == "warn rename refused: the body is no JSON"), "{:?}", crate::logging::captured::lines());
    }
}
