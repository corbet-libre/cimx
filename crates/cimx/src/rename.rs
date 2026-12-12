//! Renaming a picture for real: the Gallery cannot change a stored name, so the picture is deleted for good and
//! uploaded again under the new name, with everything attached to it carried over, and nothing lost.
//!
//! Order: a preflight refuses what cannot be carried (other people's comments and likes, anything another account can
//! read, a video's faces, a change of file type, the trash, an external library); then the whole picture is recorded,
//! its original held on disk (checksum checked), deleted for good, waited for until the Gallery has removed it (the
//! same bytes are refused while the old row exists), uploaded under the new name, and every recorded item replayed and
//! compared. Each step is written to a journal before the next starts, so a rename stopped anywhere resumes where it
//! stopped: an upload refused because the old picture still exists goes back to deleting it; a deleted picture whose
//! upload failed is uploaded from the held file. The held file goes only when the comparison is equal.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use immich_api::{AlbumChanges, AssetChanges, Client, UploadOutcome};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// The fork's clean-up queues, where a "keep" decision may be recorded per picture.
const CLEANUP_QUEUES: [&str; 5] = ["rewind", "space_hogs", "bursts", "screenshots", "blurry"];

/// A face as recorded: its box on the picture and who it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FaceRow {
    pub person: Option<String>,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub image_width: u32,
    pub image_height: u32,
    pub manual: bool,
}

/// Everything carried from the old picture to the new one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub file_name: String,
    pub checksum: String,
    pub file_created_at: String,
    pub file_modified_at: String,
    pub favorite: bool,
    pub visibility: Option<Value>,
    pub description: Option<String>,
    pub rating: Option<i64>,
    pub date_time_original: Option<String>,
    pub time_zone: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub live_photo_video_id: Option<String>,
    pub duplicate_id: Option<String>,
    /// Tag ids.
    pub tags: BTreeSet<String>,
    /// Album ids, and those it is the cover of.
    pub albums: BTreeSet<String>,
    pub covers: BTreeSet<String>,
    /// Individual share links holding it (album links follow the album).
    pub shared_links: BTreeSet<String>,
    pub memories: BTreeSet<String>,
    /// Key-value metadata, by key.
    pub metadata: BTreeMap<String, Value>,
    pub edits: Value,
    pub adjust: Value,
    /// The stack: the other members, and whether this picture led it (else the lead's id).
    pub stack_others: Vec<String>,
    pub stack_lead: Option<String>,
    pub faces: Vec<FaceRow>,
    /// People whose cover is a face on this picture.
    pub person_covers: BTreeSet<String>,
    /// Clean-up queues the picture is listed in.
    pub cleanup_queues: BTreeSet<String>,
}

/// How far a rename got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    Recorded,
    Held,
    Deleted,
    Purged,
    Uploaded,
    Done,
}

/// The journal of one rename, kept in the state folder until it is done.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Journal {
    pub old_id: String,
    pub new_name: String,
    pub step: Step,
    pub snapshot: Snapshot,
    pub new_id: Option<String>,
}

/// Why a rename is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

fn journal_file(state: &Path, old_id: &str) -> PathBuf {
    state.join("renames").join(format!("{old_id}.json"))
}

fn held_file(state: &Path, old_id: &str) -> PathBuf {
    state.join("renames").join(format!("{old_id}.original"))
}

fn save(state: &Path, journal: &Journal) -> anyhow::Result<()> {
    std::fs::create_dir_all(state.join("renames"))?;
    crate::drive::write_durably(&journal_file(state, &journal.old_id), &serde_json::to_vec_pretty(journal)?)?;
    Ok(())
}

/// The renames not finished, as journalled.
pub fn unfinished(state: &Path) -> Vec<Journal> {
    let Ok(entries) = std::fs::read_dir(state.join("renames")) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "json"))
        .filter_map(|entry| std::fs::read(entry.path()).ok())
        .filter_map(|bytes| serde_json::from_slice::<Journal>(&bytes).ok())
        .filter(|journal| journal.step != Step::Done)
        .collect()
}

/// The file type a name says, with `jpeg` and `jpg` as one.
fn kind_of(name: &str) -> String {
    let extension = Path::new(name).extension().map(|extension| extension.to_string_lossy().to_lowercase()).unwrap_or_default();
    if extension == "jpeg" { "jpg".to_owned() } else { extension }
}

/// Whether the new name keeps the file type and is a plain name.
pub fn name_allowed(old: &str, new: &str) -> Result<(), Refusal> {
    if new.is_empty() || new.contains('/') || new.starts_with('.') {
        return Err(Refusal(format!("`{new}` is not a plain file name")));
    }
    if kind_of(old) != kind_of(new) {
        return Err(Refusal(format!("`{new}` changes the file type of `{old}` (the stored extension sets it)")));
    }
    Ok(())
}

async fn raw(client: &Client, method: &str, segments: &[&str], query: &[(&str, &str)], body: Option<&Value>) -> anyhow::Result<Value> {
    Ok(client.raw_json(method, segments, query, body).await?)
}

/// The picture ids a clean-up queue lists, all pages.
async fn cleanup_queue(client: &Client, queue: &str) -> anyhow::Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut query = vec![("limit", "500")];
        if let Some(cursor) = cursor.as_deref() {
            query.push(("cursor", cursor));
        }
        let page = raw(client, "GET", &["cleanup", "queues", queue], &query, None).await?;
        for item in page["items"].as_array().into_iter().flatten() {
            ids.extend(item["id"].as_str().map(str::to_owned));
        }
        for group in page["groups"].as_array().into_iter().flatten() {
            for item in group["assets"].as_array().or_else(|| group["items"].as_array()).into_iter().flatten() {
                ids.extend(item["id"].as_str().map(str::to_owned));
            }
        }
        match page["nextCursor"].as_str() {
            Some(next) if !next.is_empty() => cursor = Some(next.to_owned()),
            _ => return Ok(ids),
        }
    }
}

/// The preflight: why the picture cannot be renamed without losing something, if it cannot.
pub async fn preflight(client: &Client, id: &str, new_name: &str) -> anyhow::Result<Result<(), Refusal>> {
    let details = client.asset_details(id).await?;
    if let Err(refusal) = name_allowed(&details.original_file_name, new_name) {
        return Ok(Err(refusal));
    }
    if details.is_trashed {
        return Ok(Err(Refusal("it is in the trash".to_owned())));
    }
    if details.library_id.is_some() {
        return Ok(Err(Refusal("it belongs to an external library, whose files are not uploaded".to_owned())));
    }
    let me = client.me().await?.id;
    if details.owner_id != me {
        return Ok(Err(Refusal("another account owns it".to_owned())));
    }
    if details.kind == immich_api::AssetKind::Video && !client.faces(id).await.unwrap_or_default().is_empty() {
        return Ok(Err(Refusal("a video's faces may be hand-edited sightings, which nothing can recreate".to_owned())));
    }
    if details.visibility != immich_api::Visibility::Timeline && !client.memories(&immich_api::MemoryFilter::default()).await?.is_empty() {
        // The Gallery lists a memory's pictures from the timeline only: an archived or hidden picture's memories
        // cannot be read, so they could not be carried.
        return Ok(Err(Refusal("it is off the timeline, where its memories cannot be read".to_owned())));
    }
    if !client.partners(&immich_api::PartnerDirection::SharedBy).await?.is_empty() {
        return Ok(Err(Refusal("the library is shared with a partner, whose own marks on it cannot be carried".to_owned())));
    }
    let albums = client.albums_where(&immich_api::AlbumFilter { containing_asset: Some(id.to_owned()), ..immich_api::AlbumFilter::default() }).await?;
    for album in &albums {
        // Another account in the album may hold favourites, comments or likes on it (a share link's visitors hold none).
        if album.members.iter().any(|member| member.user.id != me) {
            return Ok(Err(Refusal(format!("the album `{}` is shared: other people may hold favourites, comments or likes on it", album.name))));
        }
        let filter = immich_api::ActivityFilter { asset_id: Some(id.to_owned()), ..immich_api::ActivityFilter::default() };
        if !client.activities(&album.id, &filter).await.unwrap_or_default().is_empty() {
            return Ok(Err(Refusal(format!("it has comments or likes in the album `{}`", album.name))));
        }
    }
    let spaces = raw(client, "POST", &["cleanup", "in-spaces"], &[], Some(&json!({"assetIds": [id]}))).await.unwrap_or(Value::Null);
    let in_space = spaces.as_object().is_some_and(|answer| answer.values().any(|value| value.as_array().is_some_and(|ids| ids.iter().any(|item| item.as_str() == Some(id)))));
    if in_space {
        return Ok(Err(Refusal("it is in a shared space, where other people may hold marks on it".to_owned())));
    }
    Ok(Ok(()))
}

/// Read everything carried.
pub async fn record(client: &Client, id: &str) -> anyhow::Result<Snapshot> {
    let details = client.asset_details(id).await?;
    let exif = details.exif.clone().unwrap_or_default();
    let mut snapshot = Snapshot {
        file_name: details.original_file_name.clone(),
        checksum: details.checksum.clone(),
        file_created_at: details.file_created_at.to_rfc3339(),
        file_modified_at: details.file_modified_at.to_rfc3339(),
        favorite: details.is_favorite,
        visibility: Some(serde_json::to_value(&details.visibility)?),
        description: exif.description.clone().filter(|text| !text.is_empty()),
        rating: exif.rating.map(i64::from),
        date_time_original: exif.date_time_original.map(|date| date.to_rfc3339()),
        time_zone: exif.time_zone.clone(),
        latitude: exif.latitude,
        longitude: exif.longitude,
        live_photo_video_id: details.live_photo_video_id.clone(),
        duplicate_id: details.duplicate_id.clone(),
        tags: details.tags.iter().map(|tag| tag.id.clone()).collect(),
        ..Snapshot::default()
    };
    for album in client.albums_where(&immich_api::AlbumFilter { containing_asset: Some(id.to_owned()), ..immich_api::AlbumFilter::default() }).await? {
        if album.thumbnail_asset_id.as_deref() == Some(id) {
            snapshot.covers.insert(album.id.clone());
        }
        snapshot.albums.insert(album.id);
    }
    for link in client.shared_links(None).await? {
        if link.kind == immich_api::SharedLinkKind::Individual && link.assets.iter().any(|asset| asset.id == id) {
            snapshot.shared_links.insert(link.id);
        }
    }
    for memory in client.memories(&immich_api::MemoryFilter::default()).await? {
        if memory.assets.iter().any(|asset| asset.id == id) {
            snapshot.memories.insert(memory.id);
        }
    }
    snapshot.metadata = client.asset_metadata(id).await?.into_iter().map(|entry| (entry.key, entry.value)).collect();
    snapshot.edits = raw(client, "GET", &["assets", id, "edits"], &[], None).await.unwrap_or(Value::Null);
    snapshot.adjust = raw(client, "GET", &["assets", id, "adjust"], &[], None).await.unwrap_or(Value::Null);
    if let Some(stack) = &details.stack {
        let stack = client.stack(&stack.id).await?;
        snapshot.stack_others = stack.assets.iter().map(|asset| asset.id.clone()).filter(|other| other != id).collect();
        snapshot.stack_lead = Some(stack.primary_asset_id.clone());
    }
    for face in client.faces(id).await? {
        snapshot.faces.push(FaceRow {
            person: face.person.as_ref().map(|person| person.id.clone()),
            left: face.left,
            top: face.top,
            right: face.right,
            bottom: face.bottom,
            image_width: face.image_width,
            image_height: face.image_height,
            manual: matches!(face.source_type, Some(immich_api::FaceSource::Manual)),
        });
    }
    for person in snapshot.faces.iter().filter_map(|face| face.person.clone()).collect::<BTreeSet<_>>() {
        let answer = raw(client, "GET", &["people", &person], &[], None).await.unwrap_or(Value::Null);
        if answer["faceAssetId"].as_str() == Some(id) {
            snapshot.person_covers.insert(person);
        }
    }
    for queue in CLEANUP_QUEUES {
        if cleanup_queue(client, queue).await.unwrap_or_default().contains(id) {
            snapshot.cleanup_queues.insert(queue.to_owned());
        }
    }
    Ok(snapshot)
}

/// Wait, at most `limit`, until the Gallery has removed the row of a picture deleted for good.
async fn wait_purged(client: &Client, id: &str, limit: std::time::Duration) -> bool {
    let started = std::time::Instant::now();
    let mut pause = std::time::Duration::from_millis(500);
    loop {
        // An unknown asset answers "not found" (the client maps the Gallery's 400 to it).
        if matches!(client.asset_details(id).await, Err(immich_api::ApiError::NotFound)) {
            return true;
        }
        if started.elapsed() + pause > limit {
            return false;
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(std::time::Duration::from_secs(5));
    }
}

/// A test may stop a rename right after a step, to prove it resumes from there.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub stop_after: Option<Step>,
}

/// Rename the picture `id` to `new_name`, or resume its unfinished rename. Returns the new picture's id.
pub async fn rename(client: &Client, state: &Path, id: &str, new_name: &str, options: Options) -> anyhow::Result<String> {
    let lowered = crate::case::lower(new_name);
    let new_name = lowered.as_str();
    let mut journal = match std::fs::read(journal_file(state, id)).ok().and_then(|bytes| serde_json::from_slice::<Journal>(&bytes).ok()) {
        Some(journal) if journal.step == Step::Done => return journal.new_id.ok_or_else(|| anyhow::anyhow!("a finished rename without its new id")),
        Some(journal) => journal,
        None => {
            if let Err(refusal) = preflight(client, id, new_name).await? {
                anyhow::bail!("refused: {refusal}");
            }
            let journal = Journal { old_id: id.to_owned(), new_name: new_name.to_owned(), step: Step::Recorded, snapshot: record(client, id).await?, new_id: None };
            save(state, &journal)?;
            journal
        }
    };
    let stop = |step: Step| options.stop_after == Some(step);
    if stop(Step::Recorded) {
        return Ok(String::new());
    }
    let held = held_file(state, id);
    loop {
        match journal.step {
            Step::Recorded => {
                client.download_original(id, &held).await?;
                let checksum = immich_api::Sha1Checksum::of_file(&held).await?.to_base64();
                if checksum != journal.snapshot.checksum {
                    std::fs::remove_file(&held).ok();
                    anyhow::bail!("the original read back does not match its checksum");
                }
                std::fs::File::open(&held)?.sync_all()?;
                journal.step = Step::Held;
            }
            Step::Held => {
                client.delete_assets(&[id.to_owned()], true).await?;
                journal.step = Step::Deleted;
            }
            Step::Deleted => {
                if !wait_purged(client, id, std::time::Duration::from_secs(600)).await {
                    anyhow::bail!("the Gallery has not removed the old picture yet; the rename resumes on the next try");
                }
                journal.step = Step::Purged;
            }
            Step::Purged => {
                let created = chrono::DateTime::parse_from_rfc3339(&journal.snapshot.file_created_at)?.with_timezone(&chrono::Utc);
                let modified = chrono::DateTime::parse_from_rfc3339(&journal.snapshot.file_modified_at)?.with_timezone(&chrono::Utc);
                match client.upload_asset(&held, &journal.new_name, created, modified).await? {
                    UploadOutcome::Created(new_id) => {
                        journal.new_id = Some(new_id);
                        journal.step = Step::Uploaded;
                    }
                    UploadOutcome::Duplicate { id: existing, .. } if existing == id => {
                        // The old picture is still there (its delete was never made, or not finished): delete it first.
                        journal.step = Step::Held;
                    }
                    UploadOutcome::Duplicate { id: existing, .. } => {
                        // Uploaded before a stop that came before the journal knew: that picture is ours.
                        journal.new_id = Some(existing);
                        journal.step = Step::Uploaded;
                    }
                }
            }
            Step::Uploaded => {
                let new_id = journal.new_id.clone().ok_or_else(|| anyhow::anyhow!("uploaded without a new id"))?;
                replay(client, &journal.snapshot, id, &new_id, true).await?;
                let differences = compare(&journal.snapshot, &record(client, &new_id).await?, id, &new_id);
                if !differences.is_empty() {
                    anyhow::bail!("the new picture differs after the replay ({}); the held original stays", differences.join(", "));
                }
                journal.step = Step::Done;
                save(state, &journal)?;
                std::fs::remove_file(&held).ok();
                // What the describing and the classifier keep under the old id follows the picture.
                crate::describe::renamed(state, id, &new_id)?;
                crate::classify::renamed(state, id, &new_id)?;
                return Ok(new_id);
            }
            Step::Done => return journal.new_id.clone().ok_or_else(|| anyhow::anyhow!("a finished rename without its new id")),
        }
        save(state, &journal)?;
        if stop(journal.step) {
            return Ok(journal.new_id.clone().unwrap_or_default());
        }
    }
}

/// A new version of a picture, saved over it in the drive: the person's own items of the old picture (tags, albums
/// and covers, share links, memories, description, rating, favourite, visibility, key-value metadata, the stack, and
/// the date and place where the new file has none) are carried to the new one, and the old one goes to the trash,
/// where it keeps everything. What belongs to the old pixels (faces, edits, adjustments) is not carried.
pub async fn carry_to_new_version(client: &Client, old_id: &str, new_id: &str) -> anyhow::Result<()> {
    let snapshot = record(client, old_id).await?;
    replay(client, &snapshot, old_id, new_id, false).await?;
    client.delete_assets(&[old_id.to_owned()], false).await?;
    Ok(())
}

/// Replay every recorded item onto the new picture; `same_bytes` false: a new version, whose faces, edits and
/// adjustments are its own, and whose own date and place win.
async fn replay(client: &Client, snapshot: &Snapshot, old_id: &str, new_id: &str, same_bytes: bool) -> anyhow::Result<()> {
    // The Gallery reads the new file's own metadata first; values set before that would be overwritten.
    crate::gallery::wait_for_metadata(client, std::time::Duration::from_secs(300)).await;
    let now = client.asset_details(new_id).await?;
    let exif = now.exif.clone().unwrap_or_default();
    let mut changes = AssetChanges { favorite: Some(snapshot.favorite), ..AssetChanges::default() };
    if let Some(visibility) = &snapshot.visibility {
        changes.visibility = serde_json::from_value(visibility.clone()).ok();
    }
    if snapshot.description != exif.description.clone().filter(|text| !text.is_empty()) {
        changes.description = Some(snapshot.description.clone().unwrap_or_default());
    }
    if snapshot.rating != exif.rating.map(i64::from) {
        changes.rating = Some(snapshot.rating.and_then(|rating| i8::try_from(rating).ok()));
    }
    let keep_own = !same_bytes && exif.date_time_original.is_some();
    if !keep_own && snapshot.date_time_original != exif.date_time_original.map(|date| date.to_rfc3339()) {
        changes.date_time_original = snapshot.date_time_original.as_deref().and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok());
        changes.time_zone = snapshot.time_zone.clone();
    }
    if !(!same_bytes && exif.latitude.is_some()) && (snapshot.latitude, snapshot.longitude) != (exif.latitude, exif.longitude) {
        changes.latitude = snapshot.latitude;
        changes.longitude = snapshot.longitude;
    }
    if snapshot.live_photo_video_id.is_some() {
        changes.live_photo_video_id = Some(snapshot.live_photo_video_id.clone());
    }
    if snapshot.duplicate_id.is_some() {
        changes.duplicate_id = Some(snapshot.duplicate_id.clone());
    }
    client.update_asset(new_id, &changes).await?;
    if !snapshot.tags.is_empty() {
        client.tag_assets_with(&snapshot.tags.iter().cloned().collect::<Vec<_>>(), &[new_id.to_owned()]).await?;
    }
    for album in &snapshot.albums {
        client.add_assets_to_album(album, &[new_id.to_owned()]).await?;
    }
    for album in &snapshot.covers {
        client.update_album(album, &AlbumChanges { thumbnail_asset_id: Some(new_id.to_owned()), ..AlbumChanges::default() }).await?;
    }
    for link in &snapshot.shared_links {
        client.add_assets_to_shared_link(link, &[new_id.to_owned()]).await?;
    }
    for memory in &snapshot.memories {
        raw(client, "PUT", &["memories", memory, "assets"], &[], Some(&json!({"ids": [new_id]}))).await?;
    }
    if !snapshot.metadata.is_empty() {
        client.set_asset_metadata(new_id, &snapshot.metadata.iter().map(|(key, value)| (key.clone(), value.clone())).collect::<Vec<_>>()).await?;
    }
    if same_bytes && snapshot.edits.as_object().is_some_and(|edits| edits["edits"].as_array().is_some_and(|items| !items.is_empty())) {
        raw(client, "PUT", &["assets", new_id, "edits"], &[], Some(&json!({"edits": snapshot.edits["edits"]}))).await?;
    }
    if same_bytes && snapshot.adjust.is_object() && snapshot.adjust.as_object().is_some_and(|adjust| !adjust.is_empty()) {
        let mut adjust = snapshot.adjust.clone();
        if let Some(fields) = adjust.as_object_mut() {
            fields.remove("assetId");
        }
        raw(client, "PUT", &["assets", new_id, "adjust"], &[], Some(&adjust)).await?;
    }
    if !snapshot.stack_others.is_empty() {
        // The old picture's delete left the others stacked without it, or unstacked (a stack of two).
        let lead_was_old = snapshot.stack_lead.as_deref() == Some(old_id);
        let lead = if lead_was_old { new_id.to_owned() } else { snapshot.stack_lead.clone().unwrap_or_default() };
        let mut members = vec![lead.clone()];
        members.extend(std::iter::once(new_id.to_owned()).chain(snapshot.stack_others.iter().cloned()).filter(|member| *member != lead));
        for other in &snapshot.stack_others {
            if let Ok(details) = client.asset_details(other).await {
                if let Some(stack) = details.stack {
                    client.delete_stack(&stack.id).await.ok();
                }
            }
        }
        let stack = client.create_stack(&members).await?;
        if stack.primary_asset_id != lead {
            client.set_stack_primary(&stack.id, &lead).await?;
        }
    }
    // Faces: a detected face at the same place gets its person back; any other recorded face is drawn again. A new
    // version's faces are its own.
    let found = if same_bytes { client.faces(new_id).await.unwrap_or_default() } else { Vec::new() };
    for face in snapshot.faces.iter().filter(|_| same_bytes) {
        let Some(person) = &face.person else { continue };
        let same_place = found.iter().find(|candidate| overlap(face, candidate) > 0.5);
        match same_place {
            Some(candidate) if candidate.person.as_ref().map(|known| &known.id) != Some(person) => {
                client.reassign_face(&candidate.id, person).await?;
            }
            Some(_) => {}
            None => {
                client
                    .create_face(&immich_api::NewFace {
                        asset_id: new_id.to_owned(),
                        person_id: person.clone(),
                        x: face.left.max(0) as u32,
                        y: face.top.max(0) as u32,
                        width: (face.right - face.left).max(1) as u32,
                        height: (face.bottom - face.top).max(1) as u32,
                        image_width: face.image_width,
                        image_height: face.image_height,
                    })
                    .await?;
            }
        }
    }
    for person in snapshot.person_covers.iter().filter(|_| same_bytes) {
        client.update_person(person, &immich_api::PersonChanges { feature_face_asset_id: Some(new_id.to_owned()), ..immich_api::PersonChanges::default() }).await?;
    }
    // A queue that lists the new picture but did not list the old one (same bytes, same date) held a "keep" for it.
    for queue in CLEANUP_QUEUES.iter().filter(|_| same_bytes) {
        if !snapshot.cleanup_queues.contains(*queue) && cleanup_queue(client, queue).await.unwrap_or_default().contains(new_id) {
            raw(client, "POST", &["cleanup", "commit"], &[], Some(&json!({"queue": queue, "keepIds": [new_id]}))).await?;
        }
    }
    Ok(())
}

/// How much two face boxes overlap (intersection over union).
fn overlap(face: &FaceRow, other: &immich_api::Face) -> f64 {
    let scale = |value: i32, from: u32, to: u32| f64::from(value) * f64::from(to.max(1)) / f64::from(from.max(1));
    let (left, top) = (scale(face.left, face.image_width, other.image_width), scale(face.top, face.image_height, other.image_height));
    let (right, bottom) = (scale(face.right, face.image_width, other.image_width), scale(face.bottom, face.image_height, other.image_height));
    let width = (right.min(f64::from(other.right)) - left.max(f64::from(other.left))).max(0.0);
    let height = (bottom.min(f64::from(other.bottom)) - top.max(f64::from(other.top))).max(0.0);
    let both = width * height;
    let union = (right - left) * (bottom - top) + f64::from((other.right - other.left) * (other.bottom - other.top)) - both;
    if union <= 0.0 { 0.0 } else { both / union }
}

/// The items that differ between the record of the old picture and that of the new one, ids mapped.
pub fn compare(old: &Snapshot, new: &Snapshot, old_id: &str, new_id: &str) -> Vec<String> {
    let mut differences = Vec::new();
    let mut check = |name: &str, same: bool| {
        if !same {
            differences.push(name.to_owned());
        }
    };
    check("checksum", old.checksum == new.checksum);
    check("favourite", old.favorite == new.favorite);
    check("visibility", old.visibility == new.visibility);
    check("description", old.description == new.description);
    check("rating", old.rating == new.rating);
    check("date taken", old.date_time_original == new.date_time_original);
    check("place", old.latitude == new.latitude && old.longitude == new.longitude);
    check("live photo", old.live_photo_video_id == new.live_photo_video_id);
    check("duplicate group", old.duplicate_id == new.duplicate_id);
    check("tags", old.tags == new.tags);
    check("albums", old.albums == new.albums);
    check("album covers", old.covers == new.covers);
    check("share links", old.shared_links == new.shared_links);
    check("memories", old.memories == new.memories);
    check("key-value metadata", old.metadata == new.metadata);
    check("edits", old.edits.get("edits") == new.edits.get("edits"));
    let lead = |lead: &Option<String>| lead.as_deref().map(|lead| if lead == old_id { new_id.to_owned() } else { lead.to_owned() });
    check("stack", old.stack_others.iter().collect::<BTreeSet<_>>() == new.stack_others.iter().collect::<BTreeSet<_>>() && lead(&old.stack_lead) == new.stack_lead);
    let people = |snapshot: &Snapshot| snapshot.faces.iter().filter_map(|face| face.person.clone()).collect::<BTreeSet<_>>();
    check("faces", people(old) == people(new));
    check("person covers", old.person_covers == new.person_covers);
    differences
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_name_keeps_the_file_type() {
        assert!(name_allowed("IMG_1.JPG", "lake_mountains.jpg").is_ok());
        assert!(name_allowed("IMG_1.jpeg", "lake.jpg").is_ok(), "jpeg and jpg are one type");
        assert!(name_allowed("IMG_1.HEIC", "lake.jpg").is_err(), "the stored extension sets the type");
        assert!(name_allowed("a.png", "sub/b.png").is_err());
        assert!(name_allowed("a.png", ".png").is_err());
    }

    #[test]
    fn the_comparison_maps_the_old_id_to_the_new_one_and_names_what_differs() {
        let old = Snapshot {
            checksum: "c".into(),
            tags: ["t".to_owned()].into(),
            stack_others: vec!["b".into()],
            stack_lead: Some("old".into()),
            faces: vec![FaceRow { person: Some("p".into()), left: 1, top: 1, right: 9, bottom: 9, image_width: 10, image_height: 10, manual: false }],
            ..Snapshot::default()
        };
        let mut new = old.clone();
        new.stack_lead = Some("new".into());
        assert!(compare(&old, &new, "old", "new").is_empty(), "the lead was the old picture: now the new one");
        new.tags.clear();
        new.faces.clear();
        assert_eq!(compare(&old, &new, "old", "new"), ["tags", "faces"]);
    }

    #[test]
    fn faces_are_matched_by_their_place_whatever_the_size_the_box_was_measured_at() {
        let recorded = FaceRow { person: Some("p".into()), left: 100, top: 100, right: 200, bottom: 200, image_width: 1000, image_height: 1000, manual: false };
        let face = |left, top, right, bottom, size| immich_api::Face {
            id: "f".into(),
            person: None,
            left,
            top,
            right,
            bottom,
            image_width: size,
            image_height: size,
            source_type: None,
        };
        assert!(overlap(&recorded, &face(50, 50, 100, 100, 500)) > 0.99, "the same box at half the size");
        assert!(overlap(&recorded, &face(400, 400, 450, 450, 500)) < 0.01);
    }

    #[test]
    fn an_unfinished_rename_is_found_in_its_journal() {
        let state = std::env::temp_dir().join(format!("cimx-rename-{}", std::process::id()));
        let journal = Journal { old_id: "a".into(), new_name: "b.jpg".into(), step: Step::Purged, snapshot: Snapshot::default(), new_id: None };
        save(&state, &journal).unwrap();
        let found = unfinished(&state);
        assert_eq!((found.len(), found[0].step), (1, Step::Purged));
        std::fs::remove_dir_all(&state).ok();
    }
}
