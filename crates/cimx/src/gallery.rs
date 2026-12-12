//! Reading the library from Immich for the layout, and creating the declared tags.
//!
//! Search answers carry no tags, so the pictures are read per tag: one paged search for each tag of the user's, and
//! one for each album. Reads only, apart from [`create_tags`].

use std::collections::{BTreeSet, HashSet};

use futures_util::{StreamExt, TryStreamExt};
use immich_api::{ApiError, AssetQuery, Client, Visibility};
use immich_mount_core::model::Asset;

use crate::declaration::{Declaration, Media};
use crate::layout::{AlbumInfo, Library, Picture, StackInfo};

/// The largest page Immich serves.
const PAGE_SIZE: u32 = 1000;
/// Searches in flight at once.
const PARALLEL: usize = 4;

/// Whether an Asset belongs in the tree of `media`: of that kind, not in the trash, not hidden or locked away. The
/// video half of a Live Photo is hidden by the Gallery, so it never shows as a video: it belongs to its picture.
fn is_shown(asset: &immich_api::Asset, media: Media) -> bool {
    !asset.is_trashed && asset.kind == media.kind() && matches!(asset.visibility, Visibility::Timeline | Visibility::Archive)
}

pub(crate) fn to_asset(asset: immich_api::Asset) -> Asset {
    Asset {
        id: asset.id,
        original_file_name: asset.original_file_name,
        local_capture_time: asset.local_date_time,
        captured_at: asset.file_created_at,
        uploaded_at: asset.created_at,
        size: asset.file_size,
        city: asset.city,
        country: asset.country,
    }
}

/// The camera that made a picture, as its metadata names it (`Apple iPhone 15`), if it does.
pub(crate) fn camera_of(asset: &immich_api::Asset) -> Option<String> {
    let parts: Vec<&str> = [asset.make.as_deref(), asset.model.as_deref()].into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// A picture as a search finds it, with its camera.
type Found = (Asset, Option<String>);

async fn search(client: &Client, query: AssetQuery, media: Media) -> Result<Vec<Found>, ApiError> {
    let query = AssetQuery { kind: Some(media.kind()), ..query };
    Ok(client.search_all_assets(&query, PAGE_SIZE).await?.into_iter().filter(|asset| is_shown(asset, media)).map(|asset| (to_asset_ref(&asset), camera_of(&asset))).collect())
}

fn to_asset_ref(asset: &immich_api::Asset) -> Asset {
    to_asset(asset.clone())
}


/// The library as the layout needs it: every picture of `media` carrying a tag of the user's, with those tags, and
/// every album with its pictures of that media. With `everything`, also the pictures without any tag, which only the
/// hunt needs. A tree of images never holds a video and a tree of videos never holds an image.
pub async fn read_library(client: &Client, media: Media, everything: bool) -> Result<Library, ApiError> {
    let me = client.me().await.ok().map(|me| me.id);
    let tags = client.tags().await?;
    // Names are read in lower case: twins that differ only by case are one tag and one album name in the tree. Of
    // twins, the one already in lower case comes last, so a map built from the list keeps it.
    let mut tag_list: Vec<(String, String)> = tags.iter().map(|tag| (tag.id.clone(), tag.value.clone())).collect();
    tag_list.sort_by_key(|(_, value)| *value == crate::case::lower(value));
    let tag_list: Vec<(String, String)> = tag_list.into_iter().map(|(id, value)| (id, crate::case::lower(&value))).collect();
    let tagged: Vec<(String, Vec<Found>)> = futures_util::stream::iter(tags)
        .map(|tag| async move {
            let query = AssetQuery { tag_ids: Some(vec![tag.id]), ..AssetQuery::default() };
            Ok::<_, ApiError>((crate::case::lower(&tag.value), search(client, query, media).await?))
        })
        .buffer_unordered(PARALLEL)
        .try_collect()
        .await?;
    let albums = client.albums().await?;
    let in_albums: Vec<(immich_api::Album, Vec<Found>)> = futures_util::stream::iter(albums)
        .map(|album| async move {
            let query = AssetQuery { album_ids: Some(vec![album.id.clone()]), ..AssetQuery::default() };
            let assets = search(client, query, media).await?;
            Ok::<_, ApiError>((album, assets))
        })
        .buffer_unordered(PARALLEL)
        .try_collect()
        .await?;
    let all = if everything { search(client, AssetQuery::default(), media).await? } else { Vec::new() };
    let stacks = client.stacks(None).await?;

    let mut library = Library { tags: tag_list, ..Library::default() };
    for asset in all {
        library_entry(&mut library, asset);
    }
    for (value, assets) in tagged {
        for asset in assets {
            let id = asset.0.id.clone();
            library_entry(&mut library, asset);
            library.pictures.get_mut(&id).expect("just added").tags.insert(value.clone());
        }
    }
    for (album, assets) in in_albums {
        // An album that holds only the other media is no business of this tree (the videos tree is not told that the
        // pictures' albums have no video in them); an album with nothing in it at all is still a fault the hunt lists.
        if assets.is_empty() && album.asset_count > 0 {
            continue;
        }
        let asset_ids = assets.iter().map(|(asset, _)| asset.id.clone()).collect();
        for asset in assets {
            library_entry(&mut library, asset);
        }
        let foreign_owner = match (album.owner(), &me) {
            (Some(owner), Some(me)) if owner.id != *me => Some(owner.email.clone()),
            _ => None,
        };
        library.albums.push(AlbumInfo { id: album.id, name: crate::case::lower(&album.name), created_at: album.created_at, foreign_owner, asset_ids });
    }
    library.albums.sort_by(|left, right| left.name.cmp(&right.name).then_with(|| left.id.cmp(&right.id)));
    library.stacks = stacks.into_iter().map(stack_info).collect();
    library.stacks.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(library)
}

/// A stack as the layout needs it: the lead first, then the other members in the Gallery's order (the order the
/// naming numbers them in).
pub(crate) fn stack_info(stack: immich_api::Stack) -> StackInfo {
    let lead_name = stack.assets.iter().find(|asset| asset.id == stack.primary_asset_id).map(|asset| asset.original_file_name.clone()).unwrap_or_default();
    let mut members = vec![stack.primary_asset_id.clone()];
    members.extend(stack.assets.into_iter().map(|asset| asset.id).filter(|id| *id != stack.primary_asset_id));
    StackInfo { id: stack.id, lead: stack.primary_asset_id, lead_name, members }
}

fn library_entry(library: &mut Library, (asset, camera): Found) {
    library.pictures.entry(asset.id.clone()).or_insert_with(|| Picture { asset, camera, tags: BTreeSet::new() });
}

/// The declared tags Immich does not have yet, in the declaration's order.
pub async fn missing_tags(client: &Client, declaration: &Declaration) -> Result<Vec<String>, ApiError> {
    let existing: HashSet<String> = client.tags().await?.into_iter().map(|tag| crate::case::lower(&tag.value)).collect();
    Ok(declaration.tags().into_iter().filter(|tag| !existing.contains(tag)).collect())
}

/// Create these tags; returns how many Immich made.
pub async fn create_tags(client: &Client, tags: &[String]) -> Result<usize, ApiError> {
    if tags.is_empty() {
        return Ok(0);
    }
    Ok(client.upsert_tags(tags).await?.len())
}

/// Put the plan's tags on (the declared tags Immich lacks are made first). Only adds: the plan's other parts are not
/// carried out here.
pub async fn add_tags(client: &Client, plan: &crate::layout::Plan) -> Result<(), ApiError> {
    if plan.tag.is_empty() {
        return Ok(());
    }
    let mut ids = crate::case::ids_by_lower_value(client.tags().await?.into_iter().map(|tag| (tag.value, tag.id)));
    let missing: Vec<String> = plan.tag.keys().filter(|tag| !ids.contains_key(*tag)).cloned().collect();
    if !missing.is_empty() {
        ids.extend(client.upsert_tags(&missing).await?.into_iter().map(|tag| (crate::case::lower(&tag.value), tag.id)));
    }
    // Every picture gets all its new tags in one call: the Gallery writes a picture's sidecar after each change and
    // reads it back, so a second change to the same picture while that runs can be lost. Pictures with the same new
    // tags share a call.
    let mut wanted: std::collections::BTreeMap<&String, std::collections::BTreeSet<&String>> = std::collections::BTreeMap::new();
    for (tag, assets) in &plan.tag {
        for asset in assets {
            wanted.entry(asset).or_default().insert(tag);
        }
    }
    let mut groups: std::collections::BTreeMap<std::collections::BTreeSet<&String>, Vec<String>> = std::collections::BTreeMap::new();
    for (asset, tags) in wanted {
        groups.entry(tags).or_default().push(asset.clone());
    }
    for (tags, assets) in groups {
        let tag_ids = tags.iter().map(|tag| ids.get(*tag).cloned().ok_or_else(|| ApiError::Protocol(format!("Immich made no tag {tag}")))).collect::<Result<Vec<_>, _>>()?;
        client.tag_assets_with(&tag_ids, &assets).await?;
    }
    Ok(())
}

/// Take the plan's `untag` tags off: the keeper's catch-alls that a specific value replaced. Nothing else is carried out
/// here.
pub async fn remove_tags(client: &Client, plan: &crate::layout::Plan) -> Result<(), ApiError> {
    if plan.untag.is_empty() {
        return Ok(());
    }
    let ids = crate::case::ids_by_lower_value(client.tags().await?.into_iter().map(|tag| (tag.value, tag.id)));
    for (tag, assets) in &plan.untag {
        // A tag the Gallery does not have is on nothing.
        if let Some(tag_id) = ids.get(tag) {
            client.untag_assets(tag_id, &assets.iter().cloned().collect::<Vec<_>>()).await?;
        }
    }
    Ok(())
}

/// The triggers whose workflows wake the keeper: a picture arrived, and its metadata was read (its date and camera).
pub const KEEPER_TRIGGERS: [&str; 2] = ["AssetCreate", "AssetMetadataExtraction"];

/// The Gallery's own workflows that wake the keeper at `url` (a webhook step), one per trigger, named
/// `cimx keeper (<trigger>)`: made or brought to that URL with `apply`, else only reported. Returns what was (or would
/// be) done, one line each.
pub async fn keeper_workflows(client: &Client, url: &str, apply: bool) -> anyhow::Result<Vec<String>> {
    let http = reqwest::Client::new();
    let base = client.api_url().as_str().trim_end_matches('/').to_owned();
    let authorise = |request: reqwest::RequestBuilder| match client.credential() {
        Some(immich_api::Credential::ApiKey(key)) => request.header("x-api-key", key),
        Some(immich_api::Credential::Session(token)) => request.bearer_auth(token),
        None => request,
    };
    let existing: Vec<serde_json::Value> = authorise(http.get(format!("{base}/workflows"))).send().await?.error_for_status()?.json().await?;
    let mut done = Vec::new();
    for trigger in KEEPER_TRIGGERS {
        let name = format!("cimx keeper ({trigger})");
        let body = serde_json::json!({
            "trigger": trigger,
            "name": name,
            "description": "Wakes the cimx keeper, which tags pictures so the folder tree can place them",
            "enabled": true,
            "steps": [{ "method": "immich-plugin-core#webhook", "config": { "url": url, "method": "POST" } }],
        });
        let found = existing.iter().find(|workflow| workflow["name"] == name.as_str());
        let current = found.and_then(|workflow| workflow["steps"].get(0)).map(|step| step["config"]["url"] == url && step["method"] == "immich-plugin-core#webhook");
        let (verb, request) = match (found, current) {
            (Some(_), Some(true)) => {
                done.push(format!("{name}: as declared"));
                continue;
            }
            (Some(workflow), _) => ("update", http.put(format!("{base}/workflows/{}", workflow["id"].as_str().unwrap_or_default()))),
            (None, _) => ("create", http.post(format!("{base}/workflows"))),
        };
        if apply {
            authorise(request.json(&body)).send().await?.error_for_status()?;
            done.push(format!("{name}: {verb}d"));
        } else {
            done.push(format!("{name}: would {verb}"));
        }
    }
    Ok(done)
}

/// Wait, at most `limit`, until the Gallery's metadata and sidecar queues are idle. A tag changed while the picture's
/// sidecar job is still pending is undone when that job runs (seen on the disposable Gallery: a tag taken off came
/// back), and a fresh upload has its metadata job pending; so every tag change waits for both first. The Gallery has
/// no event for it, so the queues are asked, at growing intervals within the limit. A credential that may not read
/// the queues (`queue.read`) waits for nothing.
pub async fn wait_for_metadata(client: &Client, limit: std::time::Duration) {
    use immich_api::admin::QueueName;
    let started = std::time::Instant::now();
    let mut pause = std::time::Duration::from_millis(250);
    loop {
        let idle = match client.queues().await {
            Ok(queues) => queues.iter().filter(|queue| matches!(queue.name, QueueName::MetadataExtraction | QueueName::Sidecar)).all(|queue| queue.is_idle()),
            Err(_) => true,
        };
        if idle || started.elapsed() + pause > limit {
            if !idle {
                log::warn!("the Gallery's metadata queues are still busy after {} s; changing tags anyway", limit.as_secs());
            }
            return;
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(std::time::Duration::from_secs(5));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// A Gallery that answers every search with the same four assets whatever the filter says (a server, or a version,
    /// that ignored the request's `type`), and keeps the search bodies it was sent. Everything else answers an empty list.
    pub(crate) async fn fake_gallery() -> (String, Arc<Mutex<Vec<String>>>) {
        let (address, searches, _) = fake_gallery_with_requests().await;
        (address, searches)
    }

    /// The same, and the request line of every request it was sent.
    pub(crate) async fn fake_gallery_with_requests() -> (String, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let searches = Arc::new(Mutex::new(Vec::new()));
        let kept = searches.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let lines = requests.clone();
        let item = |id: &str, name: &str, kind: &str, visibility: &str, trashed: bool, extra: &str| {
            format!(
                r#"{{"id":"{id}","originalFileName":"{name}","fileCreatedAt":"2026-03-09T10:00:00.000Z","localDateTime":"2026-03-09T10:00:00.000Z","type":"{kind}","visibility":"{visibility}","isTrashed":{trashed}{extra}}}"#
            )
        };
        let items = [
            item("still", "IMG_0001.JPG", "IMAGE", "timeline", false, r#","livePhotoVideoId":"motion""#),
            item("motion", "IMG_0001.MOV", "VIDEO", "hidden", false, ""),
            item("clip", "IMG_0002.MOV", "VIDEO", "timeline", false, ""),
            item("gone", "IMG_0003.MOV", "VIDEO", "timeline", true, ""),
            item("shot", "IMG_0004.PNG", "IMAGE", "archive", false, ""),
        ]
        .join(",");
        let search = format!(r#"{{"assets":{{"items":[{items}],"nextCursor":null}}}}"#);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (kept, search, lines) = (kept.clone(), search.clone(), lines.clone());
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
                    let text = String::from_utf8_lossy(&received).into_owned();
                    lines.lock().unwrap().push(text.lines().next().unwrap_or_default().to_owned());
                    let sent = text.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
                    let body = if text.starts_with("POST") && text.contains("/search/metadata") {
                        kept.lock().unwrap().push(sent.clone());
                        // The assets of an album: none, whatever the album says it holds.
                        if sent.contains("albumIds") { r#"{"assets":{"items":[],"nextCursor":null}}"#.to_owned() } else { search }
                    } else if text.starts_with("GET") && text.contains("/albums") {
                        r#"[{"id":"held","albumName":"Holds the other media","assetCount":3,"createdAt":"2026-01-01T00:00:00.000Z"},{"id":"bare","albumName":"Bare","assetCount":0,"createdAt":"2026-01-01T00:00:00.000Z"}]"#.to_owned()
                    } else {
                        "[]".to_owned()
                    };
                    let answer = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ = stream.write_all(answer.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (address, searches, requests)
    }

    #[tokio::test]
    async fn the_image_tree_shows_images_only_and_the_video_tree_videos_only_and_a_live_photos_motion_part_is_no_video() {
        let (server, searches) = fake_gallery().await;
        let client = Client::new(&server, None, "cimx-tests").unwrap();
        let ids = |library: &Library| library.pictures.keys().cloned().collect::<Vec<_>>();
        let images = read_library(&client, Media::Image, true).await.unwrap();
        assert_eq!(ids(&images), ["shot", "still"], "no video, whatever the server sends: the clip, the trashed one and the hidden motion part stay out");
        let videos = read_library(&client, Media::Video, true).await.unwrap();
        assert_eq!(ids(&videos), ["clip"], "the hidden motion part of the Live Photo is not a video; it belongs to its picture");
        assert_eq!(images.albums.iter().map(|album| album.name.as_str()).collect::<Vec<_>>(), ["bare"], "an album that holds only the other media is left out, an empty one stays a fault");
        let bodies = searches.lock().unwrap().clone();
        assert!(bodies.iter().any(|body| body.contains(r#""type":{"eq":"IMAGE"}"#)) && bodies.iter().any(|body| body.contains(r#""type":{"eq":"VIDEO"}"#)), "the search itself asks for the media: {bodies:?}");
    }

    #[tokio::test]
    async fn a_dry_run_counts_the_pictures_per_folder_and_those_no_folder_shows_for_each_tree() {
        let (server, _) = fake_gallery().await;
        let client = Client::new(&server, None, "cimx-tests").unwrap();
        let images = Declaration::parse(
            "[kinds.year]\ntags = [\"2026\"]\nderive = \"year\"\n[[folders]]\nname = \"photos\"\nlevels = [\"year\"]\ncomplete = true\n\
             [[folders]]\nname = \"screenshots\"\nlevels = [\"year\"]\ncomplete = true\n[[rules]]\ntags = [\"screenshots\"]\nname = \".png\"\n\
             [[source_albums]]\nalbum = \"Recents\"\ncategory = \"photos\"\nfallback = true\n",
        )
        .unwrap();
        let done = crate::keep::pass(&client, &images, false, None).await.unwrap();
        assert!(!done.applied);
        assert_eq!((done.unplaced, done.folders["screenshots"], done.folders["photos"]), (1, 1, 0), "the still has no rule and is in no album: unplaced; the screenshot by its name");
        let videos = Declaration::parse(
            "media = \"video\"\n[kinds.year]\ntags = [\"2026\"]\nderive = \"year\"\n[[folders]]\nname = \"clips\"\nlevels = [\"year\"]\ncomplete = true\n\
             [[rules]]\ntags = [\"clips\"]\nname = \".mov\"\n",
        )
        .unwrap();
        let done = crate::keep::pass(&client, &videos, false, None).await.unwrap();
        assert_eq!((done.unplaced, done.folders["clips"]), (0, 1), "the one video, tagged by its rule and placed under its year");
        assert_eq!(done.added["clips"], 1);
    }

    fn asset(kind: immich_api::AssetKind, visibility: Visibility, trashed: bool) -> immich_api::Asset {
        let now = chrono::Utc::now();
        immich_api::Asset {
            id: "a".into(),
            original_file_name: "a".into(),
            file_created_at: now,
            local_date_time: now.naive_utc(),
            file_modified_at: now,
            created_at: now,
            updated_at: now,
            kind,
            visibility,
            is_trashed: trashed,
            is_favorite: false,
            checksum: String::new(),
            original_mime_type: None,
            file_size: None,
            city: None,
            country: None,
            make: None,
            model: None,
            description: None,
            duration_ms: None,
            stack_id: None,
            live_photo_video_id: None,
        }
    }

    #[test]
    fn what_is_shown_depends_on_the_media_the_visibility_and_the_trash() {
        use immich_api::AssetKind::{Image, Video};
        assert!(is_shown(&asset(Image, Visibility::Timeline, false), Media::Image));
        assert!(is_shown(&asset(Video, Visibility::Archive, false), Media::Video));
        assert!(!is_shown(&asset(Video, Visibility::Timeline, false), Media::Image));
        assert!(!is_shown(&asset(Image, Visibility::Timeline, false), Media::Video));
        assert!(!is_shown(&asset(Video, Visibility::Hidden, false), Media::Video), "a Live Photo's motion part");
        assert!(!is_shown(&asset(Video, Visibility::Locked, false), Media::Video));
        assert!(!is_shown(&asset(Image, Visibility::Timeline, true), Media::Image));
        assert!(!is_shown(&asset(immich_api::AssetKind::Other("AUDIO".into()), Visibility::Timeline, false), Media::Image));
    }
}
