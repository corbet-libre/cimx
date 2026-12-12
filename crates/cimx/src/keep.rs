//! The keeper: tags the library so the tree can place it. It only adds tags, never removes one and never deletes.
//!
//! - A picture without any top folder's tag that is in a declared source album (a phone's system album) gets what that
//!   album signals: a category and level values (the phone's camera roll: photos; its screenshots: screenshots and the
//!   phone as device; a messenger's album: what came by it), or, for a received picture without a category, nothing:
//!   the classifier decides, whatever its metadata says.
//! - Otherwise, a picture in a placed album gets that album's place tags (a stray picture added to an album in the app).
//! - Otherwise, the first declared rule that matches it gives it its first tags (camera pictures, screenshots by name);
//!   failing that, a category the describing step's free classifying rules settle, when it is a top folder, is its tag.
//! - In a top folder declared `complete`, a picture missing a level's value gets it where the kind says how to read it
//!   from the picture itself (`derive`: its year, its month, its camera).
//!
//! Albums made in the app need nothing: the tree places an album by its pictures. What the keeper cannot fix the
//! hunt lists.

use std::collections::BTreeSet;

use chrono::Datelike;

use crate::declaration::{Declaration, Derive, Rule};
use crate::layout::{build, place_of, Picture, Library, Plan};

/// The tags the keeper adds, as a plan (tags only).
/// Whether a picture was received rather than made by us: it is in a source album declared `ours = false`.
pub fn received(declaration: &Declaration, library: &Library, id: &str) -> bool {
    declaration
        .source_albums
        .iter()
        .filter(|source| source.ours == Some(false))
        .any(|source| library.albums.iter().any(|album| crate::case::same(&album.name, &source.album) && album.asset_ids.iter().any(|asset| asset == id)))
}

pub fn plan(declaration: &Declaration, library: &Library) -> Plan {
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
    let mut plan = Plan::default();
    for (id, picture) in &library.pictures {
        let mut tags = picture.tags.clone();
        if !tags.iter().any(|tag| top.contains(&tag.as_str())) {
            // Where it came from first: the first declared source album it is in that says anything.
            let source = declaration.source_albums.iter().find(|source| {
                (source.category.is_some() || source.ours == Some(false))
                    && library.albums.iter().any(|album| crate::case::same(&album.name, &source.album) && album.asset_ids.contains(id))
            });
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
                    if let Some(rule) = declaration.rules.iter().find(|rule| matches(rule, picture)) {
                        tags.extend(rule.tags.iter().cloned());
                    } else if let Some(category) =
                        crate::describe::category_of(declaration, &tags, &picture.asset.original_file_name, picture.camera.as_deref()).filter(|category| top.contains(&category.as_str()))
                    {
                        // A category the free classifying rules settle, when it is a top folder, is that folder's tag.
                        tags.insert(category);
                    }
                }
            }
        }
        // A picture already in a source album's category gets that source's level values too, should they be missing
        // (a write the Gallery lost, or a tag taken off by hand that the source still says).
        let said: Vec<String> = declaration
            .source_albums
            .iter()
            .filter(|source| source.category.as_ref().is_some_and(|category| tags.contains(category)))
            .filter(|source| library.albums.iter().any(|album| crate::case::same(&album.name, &source.album) && album.asset_ids.contains(id)))
            .flat_map(|source| source.tags.iter().cloned())
            .collect();
        tags.extend(said);
        complete(declaration, picture, &mut tags);
        for tag in tags.difference(&picture.tags) {
            plan.tag.entry(tag.clone()).or_default().insert(id.clone());
        }
    }
    plan
}

fn matches(rule: &Rule, picture: &Picture) -> bool {
    let camera = rule.camera.is_none_or(|wanted| wanted == picture.camera.is_some());
    let name = rule.name.as_deref().is_none_or(|part| picture.asset.original_file_name.to_lowercase().contains(&part.to_lowercase()));
    camera && name
}

/// Fill the levels of `complete` top folders the picture is in from what the picture says of itself, in order.
fn complete(declaration: &Declaration, picture: &Picture, tags: &mut BTreeSet<String>) {
    let folders: Vec<_> = declaration.folders.iter().filter(|folder| folder.complete && tags.contains(folder.tag())).collect();
    for folder in folders {
        for kind_name in &folder.levels {
            let kind = &declaration.kinds[kind_name];
            if kind.tags.iter().any(|value| tags.contains(value)) {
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
            // Levels are filled in order: in a strict tree one it cannot read ends it, so no picture is left with a
            // skipped level; in a skip tree it is passed over (photos: no theme, but its year).
            match value.filter(|value| kind.tags.contains(value)) {
                Some(value) => {
                    tags.insert(value);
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

    #[tokio::test]
    async fn the_helper_answers_each_request_at_once_and_ends_when_idle() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        // Nothing answers on port 9: the passes (the case guard among them) fail at once, which the helper logs and survives.
        let client = immich_api::Client::new("http://127.0.0.1:9", None, "cimx-tests").unwrap();
        let helper = tokio::spawn(serve(listener, client, Declaration::parse(DECLARATION).unwrap(), std::time::Duration::from_millis(300), None, None, true));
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
        let helper = tokio::spawn(serve(listener, client, Declaration::parse(DECLARATION).unwrap(), std::time::Duration::from_millis(300), Some(describer), Some(renames), false));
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
    /// Whether the tags were put on (`false`: a dry run).
    pub applied: bool,
}

/// One pass: read the whole library, add the tags of the plan (unless `apply` is false: a dry run), count what is
/// left.
pub async fn pass(client: &immich_api::Client, declaration: &Declaration, apply: bool) -> Result<Pass, immich_api::ApiError> {
    let library = crate::gallery::read_library(client, true).await?;
    let plan = plan(declaration, &library);
    if apply && !plan.tag.is_empty() {
        crate::gallery::wait_for_metadata(client, std::time::Duration::from_secs(120)).await;
        crate::gallery::add_tags(client, &plan).await?;
    }
    let after = build(declaration, &plan.applied(&library));
    let pictures: BTreeSet<&String> = plan.tag.values().flatten().collect();
    Ok(Pass {
        pictures_tagged: pictures.len(),
        tags_added: plan.tag.values().map(BTreeSet::len).sum(),
        left: crate::status::hunt_counts(&after.findings),
        added: plan.tag.iter().map(|(tag, ids)| (tag.clone(), ids.len())).collect(),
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
    Ok(run.items.iter().filter(|item| item.status == "ok").count())
}

/// The keeper as a socket-started helper: every HTTP request on `listener` (the Gallery's workflow webhook, or anyone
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
    declaration: Declaration,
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
            let (client, declaration, describer, renames, lock) = (client.clone(), declaration.clone(), describer.clone(), renames.clone(), one_at_a_time.clone());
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
                match pass(&client, &declaration, true).await {
                    Ok(done) => log::info!("keeper pass: {}", serde_json::to_string(&done).unwrap_or_default()),
                    Err(error) => log::warn!("keeper pass failed: {error}"),
                }
                if let Some(describer) = &describer {
                    match describe_pass(&client, &declaration, describer).await {
                        Ok(described) => log::info!("describing pass: {described} described"),
                        Err(error) => log::warn!("describing pass failed: {error}"),
                    }
                    // Machine names applied to the files, where renames are on and share the describing state.
                    if renames.as_deref() == Some(describer.state.as_path()) {
                        let _held = lock.lock().await;
                        match crate::filenames::plan(&client, &declaration, &describer.state).await {
                            Ok(planned) => {
                                let done = crate::filenames::apply(&client, &describer.state, &planned).await;
                                log::info!("names: {} of {} files renamed", done.iter().filter(|(_, result)| result.is_ok()).count(), done.len());
                            }
                            Err(error) => log::warn!("names: {error}"),
                        }
                    }
                    // Adopted theme values (declared by a person) given to the pictures described since.
                    if declaration.themes.iter().any(|themes| declaration.kinds.get(&themes.kind).is_some_and(|kind| !kind.tags.is_empty())) {
                        match crate::gallery::read_library(&client, false).await {
                            Ok(library) => {
                                for themes in &declaration.themes {
                                    match crate::themes::adopt(&client, &declaration, &library, &describer.state, themes, true).await {
                                        Ok(adopted) => log::info!("themes: {} pictures of {} given a {}", adopted.tag.values().map(BTreeSet::len).sum::<usize>(), themes.folder, themes.kind),
                                        Err(error) => log::warn!("themes of {}: {error}", themes.folder),
                                    }
                                }
                            }
                            Err(error) => log::warn!("themes: {error}"),
                        }
                    }
                    // The state for the reporter, as the pass left it.
                    let status = crate::status::describing(&describer.state, f64::from(declaration.describe.neurons_per_day), renames.as_deref());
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
