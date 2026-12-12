//! Contract tests: cimx against a real, disposable Immich server, such as the one `lab/immich-server/ci.sh` starts.
//!
//! They create tags, albums and pictures (small PNGs made here), so they refuse to run unless the server is declared
//! disposable. All `#[ignore]`d. In CI, `.ci/contract.sh` runs them against a disposable server; by hand:
//!
//! ```sh
//! set -a; . lab/immich-server/.env.local; set +a
//! CIMX_DISPOSABLE=1 cargo test -p cimx --test contract -- --ignored --test-threads=1
//! ```
//!
//! Environment: `IMMICH_URL`, `IMMICH_API_KEY_FULL`, `CIMX_DISPOSABLE=1`.

use std::path::PathBuf;

use cimx::declaration::Declaration;
use cimx::drive::Drive;
use cimx::gallery::{create_tags, missing_tags, read_library};
use cimx::layout::{build, tag_key, top_key};
use immich_api::{Client, Credential, UploadOutcome};
use immich_mount_core::tree::{StoreError, Stored, TreeExtension};

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; source lab/immich-server/.env.local"))
}

fn client() -> Client {
    assert_eq!(env("CIMX_DISPOSABLE"), "1", "these tests write to the server: run them against a disposable one only");
    Client::new(&env("IMMICH_URL"), Some(Credential::ApiKey(env("IMMICH_API_KEY_FULL"))), "cimx/contract-tests").unwrap()
}

#[tokio::test]
#[ignore]
async fn declared_tags_are_created_once_and_tagged_pictures_land_in_their_folders() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let (top, device, other) = (format!("cxtop{run}"), format!("cxdev{run}"), format!("cxother{run}"));
    let declaration = Declaration::parse(&format!(
        "[kinds.device]\ntags = [\"{device}\", \"{other}\"]\n[[folders]]\nname = \"{top}\"\nlevels = [\"device\"]\n"
    ))
    .unwrap();

    let missing = missing_tags(&client, &declaration).await.unwrap();
    assert_eq!(missing, [top.clone(), device.clone(), other.clone()]);
    assert_eq!(create_tags(&client, &missing).await.unwrap(), 3);
    assert!(missing_tags(&client, &declaration).await.unwrap().is_empty(), "applying twice creates nothing");

    let tags = client.tags().await.unwrap();
    let id_of = |value: &str| tags.iter().find(|tag| tag.value == value).unwrap().id.clone();
    let mut uploaded = Vec::new();
    for index in 1..=2 {
        let file = unique_png(&format!("{run}-tags-{index}"));
        match client.upload_asset(&file, &format!("tags-{run}-{index}.png"), chrono::Utc::now(), chrono::Utc::now()).await.unwrap() {
            UploadOutcome::Created(id) => uploaded.push(id),
            other => panic!("a new picture expected, got {other:?}"),
        }
    }
    let (deep, shallow) = (uploaded[0].clone(), uploaded[1].clone());
    client.tag_assets_with(&[id_of(&top), id_of(&device)], std::slice::from_ref(&deep)).await.unwrap();
    client.tag_assets_with(&[id_of(&top)], std::slice::from_ref(&shallow)).await.unwrap();

    cimx::gallery::wait_for_metadata(&client, std::time::Duration::from_secs(120)).await;
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    let layout = build(&declaration, &library);
    let folder = top_key(&declaration.folders[0]);
    assert_eq!(layout.paths_of(&deep), [vec![folder.clone(), tag_key(&device)]]);
    assert_eq!(layout.paths_of(&shallow), [vec![folder.clone()]]);
    assert!(layout.listings[&vec![folder, tag_key(&other)]].assets.is_empty(), "a declared value shows, empty");

    for tag in [&top, &device, &other] {
        client.delete_tag(&id_of(tag)).await.unwrap();
    }
}

/// A small PNG whose pixels come from `nonce`, so its checksum is new to the server. Stored deflate blocks: no
/// compression library needed.
fn unique_png(nonce: &str) -> PathBuf {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }
    fn chunk(kind: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        let typed = [kind, data].concat();
        out.extend_from_slice(&typed);
        out.extend_from_slice(&crc32(&typed).to_be_bytes());
        out
    }
    let (width, height) = (16u32, 16u32);
    let seed: Vec<u8> = nonce.bytes().chain(std::iter::repeat(0x5a)).take(64).collect();
    let mut raw = Vec::new();
    for row in 0..height {
        raw.push(0); // no filter
        for column in 0..width {
            let index = (row * width + column) as usize;
            raw.extend_from_slice(&[seed[index % seed.len()], (row * 16) as u8, (column * 16) as u8]);
        }
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &raw {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    let mut zlib = vec![0x78, 0x01, 0x01];
    zlib.extend_from_slice(&(raw.len() as u16).to_le_bytes());
    zlib.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut header = width.to_be_bytes().to_vec();
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    let png = [b"\x89PNG\r\n\x1a\n".to_vec(), chunk(b"IHDR", &header), chunk(b"IDAT", &zlib), chunk(b"IEND", &[])].concat();
    let path = std::env::temp_dir().join(format!("cimx-contract-{nonce}.png"));
    std::fs::write(&path, png).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn saving_into_folders_tags_refuses_or_adds_duplicates_and_makes_albums() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let (shots, pics, device) = (format!("cxshots{run}"), format!("cxpics{run}"), format!("cxdev{run}"));
    let declaration = Declaration::parse(&format!(
        "[kinds.device]\ntags = [\"{device}\"]\n[[folders]]\nname = \"{shots}\"\nlevels = [\"device\"]\nduplicates = \"refuse\"\n[[folders]]\nname = \"{pics}\"\n"
    ))
    .unwrap();
    let state = std::env::temp_dir().join(format!("cimx-contract-state-{run}"));
    let drive = Drive::new(declaration.clone(), client.clone(), &state).unwrap();
    let (shots_key, pics_key) = (top_key(&declaration.folders[0]), top_key(&declaration.folders[1]));
    let modified = chrono::Utc::now();

    // A new picture gets exactly the folder's tags.
    let first = unique_png(&format!("{run}-1"));
    let name = format!("first-{run}.png");
    let deep = vec![shots_key.clone(), tag_key(&device)];
    let (shots_only, pics_only) = (vec![shots_key.clone()], vec![pics_key.clone()]);
    assert_eq!(drive.store(&deep, &first, &name, modified).await, Ok(Stored::Placed));
    // The same bytes again: refused where the folder refuses duplicates, given the tags where it adds them.
    assert_eq!(drive.store(&shots_only, &first, "again.png", modified).await, Err(StoreError::Duplicate));
    assert_eq!(drive.store(&pics_only, &first, "again.png", modified).await, Ok(Stored::Placed));

    // A folder made in the tree is an album, made in Immich with its first picture, where it was made.
    let album_name = format!("Trip {run}");
    let part = drive.make_folder(&pics_only, &album_name).unwrap();
    let second = unique_png(&format!("{run}-2"));
    assert_eq!(drive.store(&[pics_key.clone(), part], &second, &format!("second-{run}.png"), modified).await, Ok(Stored::Placed));

    cimx::gallery::wait_for_metadata(&client, std::time::Duration::from_secs(120)).await;
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    let layout = build(&declaration, &library);
    let id_named = |wanted: &str| library.pictures.iter().find(|(_, picture)| picture.asset.original_file_name == wanted).map(|(id, _)| id.clone()).unwrap();
    let first_id = id_named(&name);
    assert_eq!(layout.paths_of(&first_id), [pics_only.clone(), deep.clone()]);
    let album = library.albums.iter().find(|album| album.name == cimx::case::lower(&album_name)).expect("the album was made (names are read in lower case)");
    let second_id = id_named(&format!("second-{run}.png"));
    assert_eq!(album.asset_ids.len(), 1);
    assert_eq!(album.asset_ids[0], second_id);
    assert_eq!(layout.paths_of(&second_id), [vec![pics_key.clone(), format!("a:{}", album.id)]]);

    client.delete_album(&album.id).await.unwrap();
    for tag in client.tags().await.unwrap().into_iter().filter(|tag| [&shots, &pics, &device].contains(&&tag.value)) {
        client.delete_tag(&tag.id).await.unwrap();
    }
}

#[test]
fn the_test_pictures_are_distinct_files_with_a_png_signature() {
    let (first, second) = (std::fs::read(unique_png("selfcheck-a")).unwrap(), std::fs::read(unique_png("selfcheck-b")).unwrap());
    assert!(first.starts_with(b"\x89PNG\r\n\x1a\n") && first.ends_with(&[0xae, 0x42, 0x60, 0x82]));
    assert_ne!(first, second);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn deleting_moving_and_renaming_change_tags_or_trash_as_declared() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let (shots, pics, one, two, three) = (format!("cxs{run}"), format!("cxp{run}"), format!("cxa{run}"), format!("cxb{run}"), format!("cxc{run}"));
    let declaration = Declaration::parse(&format!(
        "[kinds.device]\ntags = [\"{one}\", \"{two}\"]\n[[folders]]\nname = \"{shots}\"\nlevels = [\"device\"]\ndelete = \"tag\"\n[[folders]]\nname = \"{pics}\"\n"
    ))
    .unwrap();
    let state = std::env::temp_dir().join(format!("cimx-contract-state3-{run}"));
    let drive = Drive::new(declaration.clone(), client.clone(), &state).unwrap();
    let (shots_key, pics_key) = (top_key(&declaration.folders[0]), top_key(&declaration.folders[1]));
    let (at_one, at_two, pics_only) = (vec![shots_key.clone(), tag_key(&one)], vec![shots_key.clone(), tag_key(&two)], vec![pics_key.clone()]);
    let now = chrono::Utc::now();
    let mut names = Vec::new();
    for (index, folder) in [&at_one, &at_one, &pics_only].into_iter().enumerate() {
        let name = format!("del-{run}-{index}.png");
        assert_eq!(drive.store(folder, &unique_png(&format!("{run}-del-{index}")), &name, now).await, Ok(Stored::Placed));
        names.push(name);
    }
    // The second picture is in both top folders.
    assert_eq!(drive.store(&pics_only, &unique_png(&format!("{run}-del-1")), "again.png", now).await, Ok(Stored::Placed));
    let ids = |library: &cimx::layout::Library| -> Vec<String> {
        names.iter().map(|name| library.pictures.iter().find(|(_, picture)| picture.asset.original_file_name == *name).map(|(id, _)| id.clone()).unwrap_or_default()).collect()
    };
    cimx::gallery::wait_for_metadata(&client, std::time::Duration::from_secs(120)).await;
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    let [first, second, third]: [String; 3] = ids(&library).try_into().unwrap();

    // The drive acts on the layout it shows: read it whole first (a visit waits only a moment for a read).
    assert!(drive.read_now().await);
    // `pics` deletes the picture: to the trash, shown nowhere.
    drive.remove(&pics_only, &third).await.unwrap();
    // `shots` deletes by tag: the second stays in `pics`.
    drive.remove(&at_one, &second).await.unwrap();
    // A move within `shots` swaps the device.
    drive.move_file(&at_one, &first, &at_two).await.unwrap();
    cimx::gallery::wait_for_metadata(&client, std::time::Duration::from_secs(120)).await;
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    let layout = build(&declaration, &library);
    assert!(!library.pictures.contains_key(&third), "trashed");
    assert_eq!(layout.paths_of(&second), std::slice::from_ref(&pics_only));
    assert_eq!(layout.paths_of(&first), std::slice::from_ref(&at_two));

    // Renaming the tag folder renames the tag in Immich.
    drive.move_folder(&at_two, std::slice::from_ref(&shots_key), &three).await.unwrap();
    let renamed = declaration.renamed(&two, &three);
    cimx::gallery::wait_for_metadata(&client, std::time::Duration::from_secs(120)).await;
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    assert!(library.tags.iter().any(|(_, value)| *value == three));
    assert_eq!(build(&renamed, &library).paths_of(&first), [vec![shots_key.clone(), tag_key(&three)]]);

    // Taking the folder away: the first shows nowhere else, so it goes to the trash with its tags.
    let drive = Drive::new(renamed.clone(), client.clone(), &state).unwrap();
    assert!(drive.read_now().await);
    drive.remove_folder(&[shots_key.clone(), tag_key(&three)]).await.unwrap();
    cimx::gallery::wait_for_metadata(&client, std::time::Duration::from_secs(120)).await;
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    assert!(!library.pictures.contains_key(&first));

    for tag in client.tags().await.unwrap().into_iter().filter(|tag| [&shots, &pics, &one, &three].contains(&&tag.value)) {
        client.delete_tag(&tag.id).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_stack_is_a_folder_that_takes_pictures_in_lets_them_out_and_goes_as_an_album_folder_does() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let pics = format!("cxk{run}");
    let declaration = Declaration::parse(&format!("[[folders]]\nname = \"{pics}\"\n")).unwrap();
    let state = std::env::temp_dir().join(format!("cimx-contract-stacks-{run}"));
    let drive = Drive::new(declaration.clone(), client.clone(), &state).unwrap();
    let folder = vec![top_key(&declaration.folders[0])];
    let now = chrono::Utc::now();
    let base = format!("cxl{run}");
    let mut names = Vec::new();
    for number in 1..=4 {
        let name = format!("{base}_{number}.png");
        assert_eq!(drive.store(&folder, &unique_png(&format!("{run}-stack-{number}")), &name, now).await, Ok(Stored::Placed));
        names.push(name);
    }
    cimx::gallery::wait_for_metadata(&client, std::time::Duration::from_secs(120)).await;
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    let id_of = |name: &str| library.pictures.iter().find(|(_, picture)| picture.asset.original_file_name == name).map(|(id, _)| id.clone()).unwrap();
    let [lead, second, third, fourth]: [String; 4] = names.iter().map(|name| id_of(name)).collect::<Vec<_>>().try_into().unwrap();
    client.create_stack(&[lead.clone(), second.clone(), third.clone()]).await.unwrap();
    let stack_of = |library: &cimx::layout::Library, member: &str| library.stacks.iter().find(|stack| stack.members.iter().any(|id| id == member)).cloned();

    // Shown: one folder named after the lead, the members inside, the lead first; the fourth beside it.
    assert!(drive.read_now().await);
    let listed = drive.list(&folder).await.unwrap();
    let stack_folder = listed.folders.iter().find(|entry| entry.key.starts_with("s:")).expect("a stack folder").clone();
    assert_eq!(stack_folder.name, base);
    assert_eq!(listed.assets.iter().map(|asset| asset.id.clone()).collect::<Vec<_>>(), std::slice::from_ref(&fourth));
    let inside = [folder.clone(), vec![stack_folder.key.clone()]].concat();
    assert_eq!(drive.list(&inside).await.unwrap().assets.first().map(|asset| asset.id.clone()), Some(lead.clone()));

    // Moved in: it joins as the last member, the lead stays.
    drive.move_file(&folder, &fourth, &inside).await.unwrap();
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    let stack = stack_of(&library, &fourth).expect("the fourth is stacked");
    assert_eq!((stack.lead.as_str(), stack.members.len()), (lead.as_str(), 4));

    // Moved out: it leaves the stack and shows beside it. The lead leaving hands the lead on.
    assert!(drive.read_now().await);
    let inside = [folder.clone(), vec![format!("s:{}", stack.id)]].concat();
    drive.move_file(&inside, &third, &folder).await.unwrap();
    drive.move_file(&inside, &lead, &folder).await.unwrap();
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    assert!(stack_of(&library, &third).is_none() && stack_of(&library, &lead).is_none());
    let stack = stack_of(&library, &second).expect("two are left");
    assert_eq!(stack.members.len(), 2);
    assert_ne!(stack.lead, lead);

    // A member deleted goes to the trash; removing the folder ends the stack and keeps the rest.
    assert!(drive.read_now().await);
    let inside = [folder.clone(), vec![format!("s:{}", stack.id)]].concat();
    drive.remove(&inside, &fourth).await.unwrap();
    drive.remove_folder(&inside).await.unwrap();
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    assert!(!library.pictures.contains_key(&fourth), "trashed");
    assert!(library.pictures.contains_key(&second) && stack_of(&library, &second).is_none());
    assert_eq!(build(&declaration, &library).paths_of(&second), std::slice::from_ref(&folder));

    client.delete_assets(&[lead, second, third], false).await.unwrap();
    for tag in client.tags().await.unwrap().into_iter().filter(|tag| tag.value == pics) {
        client.delete_tag(&tag.id).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_keeper_tags_by_rules_fills_complete_folders_and_places_strays_and_its_workflows_are_declared() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let (shots, pics) = (format!("cxks{run}"), format!("cxkp{run}"));
    let declaration = Declaration::parse(&format!(
        "[kinds.year]\ntags = [\"2025\"]\nderive = \"year\"\n[kinds.month]\ntags = [\"02\"]\nderive = \"month\"\n\
         [[folders]]\nname = \"{shots}\"\nlevels = [\"year\", \"month\"]\ncomplete = true\n[[folders]]\nname = \"{pics}\"\n\
         [[rules]]\ntags = [\"{shots}\"]\nname = \"shot{run}\"\n"
    ))
    .unwrap();
    let taken = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2025, 2, 3, 12, 0, 0).unwrap();
    let upload = |file: PathBuf, name: String| {
        let client = client.clone();
        async move {
            match client.upload_asset(&file, &name, taken, taken).await.unwrap() {
                UploadOutcome::Created(id) => id,
                other => panic!("a new picture expected, got {other:?}"),
            }
        }
    };
    let shot = upload(unique_png(&format!("{run}-keep-shot")), format!("shot{run}.png")).await;
    let placed = upload(unique_png(&format!("{run}-keep-placed")), format!("placed{run}.png")).await;
    let stray = upload(unique_png(&format!("{run}-keep-stray")), format!("stray{run}.png")).await;
    let tags = client.upsert_tags(std::slice::from_ref(&pics)).await.unwrap();
    client.tag_assets_with(&[tags[0].id.clone()], std::slice::from_ref(&placed)).await.unwrap();
    let album = client
        .create_album(&immich_api::NewAlbum { name: format!("Strays {run}"), asset_ids: vec![placed.clone(), stray.clone()], ..immich_api::NewAlbum::default() })
        .await
        .unwrap();

    let done = cimx::keep::pass(&client, &declaration, true, None).await.unwrap();
    assert!(done.pictures_tagged >= 2, "{done:?}");
    cimx::gallery::wait_for_metadata(&client, std::time::Duration::from_secs(120)).await;
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    let tags_of = |id: &str| library.pictures.get(id).map(|picture| picture.tags.clone()).unwrap_or_default();
    assert!(["2025", "02", shots.as_str()].iter().all(|tag| tags_of(&shot).contains(*tag)), "{:?}", tags_of(&shot));
    assert!(tags_of(&stray).contains(&pics), "the stray takes the album's place");
    let layout = build(&declaration, &library);
    assert_eq!(layout.paths_of(&shot), [vec![top_key(&declaration.folders[0]), tag_key("2025"), tag_key("02")]]);

    let url = "http://127.0.0.1:1/";
    let first = cimx::gallery::keeper_workflows(&client, url, true).await.unwrap();
    assert!(first.iter().all(|line| line.ends_with("created") || line.ends_with("as declared")), "{first:?}");
    let again = cimx::gallery::keeper_workflows(&client, url, false).await.unwrap();
    assert!(again.iter().all(|line| line.ends_with("as declared")), "{again:?}");

    client.delete_album(&album.id).await.unwrap();
    for tag in client.tags().await.unwrap().into_iter().filter(|tag| [&shots, &pics].contains(&&tag.value)) {
        client.delete_tag(&tag.id).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn stacking_and_describing_dry_runs_read_and_plan_but_write_nothing() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let declaration = Declaration::parse(&format!("[[folders]]\nname = \"cxd{run}\"\n")).unwrap();
    for index in 0..2 {
        let file = unique_png(&format!("{run}-describe-{index}"));
        client.upload_asset(&file, &format!("describe-{run}-{index}.png"), chrono::Utc::now(), chrono::Utc::now()).await.unwrap();
    }
    let stacks = cimx::stack::run(&client, &declaration, false).await.unwrap();
    assert_eq!(stacks.made, 0, "a dry run makes no stack");
    let state = std::env::temp_dir().join(format!("cimx-contract-describe-{run}"));
    let endpoints = cimx::describe::Endpoints { order: declaration.describe.endpoints.clone(), local: None, workers: None };
    let planned = cimx::describe::run(&client, &declaration, &state, &cimx::describe::Selection { limit: 5, ..Default::default() }, &endpoints, cimx::describe::Mode::Plan).await.unwrap();
    assert!(planned.items.len() >= 2 && planned.items.iter().all(|item| item.status == "planned" && item.estimate > 0.0), "{planned:?}");
    assert_eq!(planned.used_today, 0.0, "nothing was spent");
    assert!(cimx::describe::described(&state).is_empty(), "nothing marked as described");
    assert!(planned.items.iter().all(|item| item.category_from == "classifier" && item.endpoint.is_none()), "no rule settles a bare PNG; no endpoint configured");
    assert!(cimx::describe::recompose(&client, &declaration, &state, false).await.unwrap().is_empty(), "nothing described, nothing to rename");
}

/// A stand-in for a describing model: answers every request with one fixed description, as an OpenAI-compatible
/// endpoint does, and counts the requests.
async fn fake_model() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/chat/completions", listener.local_addr().unwrap());
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = calls.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { return };
            let counted = counted.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = vec![0u8; 65536];
                loop {
                    let Ok(count) = stream.read(&mut buffer).await else { return };
                    if count == 0 {
                        return;
                    }
                    request.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .lines()
                            .find_map(|line| line.to_lowercase().strip_prefix("content-length:").map(|value| value.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let answer = r#"{"caption":"A wide view of mountains above a lake.","setting":"lake","subject":"mountains","keywords":["mountains","lake","calm water"],"medium":"photo","people":0}"#;
                let body = serde_json::json!({"choices": [{"message": {"content": answer}}], "usage": {"prompt_tokens": 600, "completion_tokens": 60}}).to_string();
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    (url, calls)
}

#[tokio::test]
#[ignore]
async fn the_keepers_helper_describes_waiting_pictures_after_its_pass_and_never_a_persons_text() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let (url, calls) = fake_model().await;
    let declaration = Declaration::parse(&format!(
        "[[folders]]\nname = \"cxe{run}\"\n[describe]\nendpoints = [\"local\"]\nlocal = {{ url = \"{url}\", model = \"fake\" }}\n"
    ))
    .unwrap();
    let mut ids = Vec::new();
    for index in 0..2 {
        let file = unique_png(&format!("{run}-event-{index}"));
        match client.upload_asset(&file, &format!("event-{run}-{index}.png"), chrono::Utc::now(), chrono::Utc::now()).await.unwrap() {
            UploadOutcome::Created(id) => ids.push(id),
            other => panic!("{other:?}"),
        }
    }
    let persons = "Our holiday, day 3";
    client.update_asset(&ids[1], &immich_api::AssetChanges { description: Some(persons.to_owned()), ..immich_api::AssetChanges::default() }).await.unwrap();
    let state = std::env::temp_dir().join(format!("cimx-contract-event-{run}"));
    std::fs::create_dir_all(&state).unwrap();
    let endpoints = cimx::describe::Endpoints { order: declaration.describe.endpoints.clone(), local: declaration.describe.local.clone(), workers: None };
    let describer = std::sync::Arc::new(cimx::keep::Describer { state: state.clone(), endpoints });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let helper = tokio::spawn(cimx::keep::serve(listener, client.clone(), vec![declaration], std::time::Duration::from_secs(30), Some(describer), None, false));
    let wake = || async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        stream.write_all(b"POST / HTTP/1.1\r\nHost: keeper\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 202"), "{answer}");
    };
    // A new upload has no preview at first: the helper is woken until both pictures are described (as the Gallery's
    // events would wake it), within two minutes.
    let expected = "A wide view of mountains above a lake.\nKeywords: mountains, lake, calm water.";
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        wake().await;
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        let done = cimx::describe::described(&state);
        if ids.iter().all(|id| done.contains(id)) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "not described within two minutes: {done:?}");
    }
    assert_eq!(client.asset(&ids[0]).await.unwrap().description.as_deref(), Some(expected), "described");
    assert_eq!(client.asset(&ids[1]).await.unwrap().description.as_deref(), Some(persons), "a person's text is never replaced");
    let record = client.asset_metadata_entry(&ids[0], cimx::describe::METADATA_KEY).await.unwrap();
    assert_eq!(record.value["status"], "ok");
    assert_eq!(record.value["name"], "mountains_lake", "the built-in profile has no slots: the keywords give the name");
    assert!(calls.load(std::sync::atomic::Ordering::SeqCst) >= 2, "the model was asked");
    helper.abort();
}

async fn upload(client: &Client, run: &str, label: &str) -> String {
    let file = unique_png(&format!("{run}-{label}"));
    match client.upload_asset(&file, &format!("IMG_{label}_{run}.png"), chrono::Utc::now(), chrono::Utc::now()).await.unwrap() {
        UploadOutcome::Created(id) => id,
        other => panic!("{other:?}"),
    }
}

async fn settle(client: &Client) {
    cimx::gallery::wait_for_metadata(client, std::time::Duration::from_secs(120)).await;
}

#[tokio::test]
#[ignore]
async fn a_rename_carries_everything_over_and_resumes_after_a_stop_at_any_step() {
    use immich_api::{AlbumChanges, AssetChanges, NewAlbum, NewFace, NewMemory, NewPerson, NewSharedLink};
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let state = std::env::temp_dir().join(format!("cimx-contract-rename-{run}"));
    let (picture, partner) = (upload(&client, &run, "carry").await, upload(&client, &run, "partner").await);
    settle(&client).await;

    // Everything a picture can carry, set on the one to be renamed.
    let taken = chrono::DateTime::parse_from_rfc3339("2021-06-05T14:30:00+02:00").unwrap();
    client
        .update_asset(
            &picture,
            &AssetChanges {
                description: Some("A person's own words.".into()),
                rating: Some(Some(4)),
                favorite: Some(true),
                date_time_original: Some(taken),
                latitude: Some(47.37),
                longitude: Some(8.54),
                ..AssetChanges::default()
            },
        )
        .await
        .unwrap();
    settle(&client).await;
    let tag = client.upsert_tags(&[format!("cxr{run}")]).await.unwrap().remove(0);
    client.tag_assets_with(std::slice::from_ref(&tag.id), std::slice::from_ref(&picture)).await.unwrap();
    settle(&client).await;
    let album = client.create_album(&NewAlbum { name: format!("cxralbum{run}"), asset_ids: vec![picture.clone(), partner.clone()], ..NewAlbum::default() }).await.unwrap();
    client.update_album(&album.id, &AlbumChanges { thumbnail_asset_id: Some(picture.clone()), ..AlbumChanges::default() }).await.unwrap();
    let link = client
        .create_shared_link(&NewSharedLink { slug: Some(format!("cxr{run}")), ..NewSharedLink::to_assets(std::slice::from_ref(&picture)) })
        .await
        .unwrap();
    client.set_asset_metadata(&picture, &[("cimx.test".to_owned(), serde_json::json!({"carried": true}))]).await.unwrap();
    let stack = client.create_stack(&[picture.clone(), partner.clone()]).await.unwrap();
    assert_eq!(stack.primary_asset_id, picture);
    let person = client.create_person(&NewPerson { name: Some(format!("Person {run}")), ..NewPerson::default() }).await.unwrap();
    client
        .create_face(&NewFace { asset_id: picture.clone(), person_id: person.id.clone(), x: 2, y: 2, width: 4, height: 4, image_width: 16, image_height: 16 })
        .await
        .unwrap();
    let memory = client
        .create_memory(&NewMemory {
            kind: immich_api::MemoryKind::OnThisDay,
            data: immich_api::MemoryData { year: 2021, person_id: None, person_name: None },
            memory_at: chrono::Utc::now(),
            asset_ids: vec![picture.clone()],
            is_saved: None,
            show_at: None,
            hide_at: None,
            seen_at: None,
        })
        .await
        .unwrap();
    settle(&client).await;
    let before = cimx::rename::record(&client, &picture).await.unwrap();
    for (item, present) in [
        ("description", before.description.is_some()),
        ("rating", before.rating == Some(4)),
        ("favourite", before.favorite),
        ("place", before.latitude.is_some()),
        ("tags", before.tags.contains(&tag.id)),
        ("album", before.albums.contains(&album.id)),
        ("cover", before.covers.contains(&album.id)),
        ("share link", before.shared_links.contains(&link.id)),
        ("metadata", before.metadata.contains_key("cimx.test")),
        ("stack", before.stack_others == [partner.clone()] && before.stack_lead.as_deref() == Some(picture.as_str())),
        ("face", before.faces.iter().any(|face| face.person.as_deref() == Some(person.id.as_str()))),
        ("memory", before.memories.contains(&memory.id)),
    ] {
        assert!(present, "the test set no {item}: {before:?}");
    }

    // A refused name: another file type.
    assert!(cimx::rename::preflight(&client, &picture, "renamed.jpg").await.unwrap().is_err());

    // Stopped after the original is held, and the journal then claims the delete happened when it did not (the
    // upload is refused as a duplicate of the old picture): the rename goes back, deletes, and finishes.
    let name = format!("renamed_{run}.png");
    let stop = |step| cimx::rename::Options { stop_after: Some(step) };
    cimx::rename::rename(&client, &state, &picture, &name, stop(cimx::rename::Step::Held)).await.unwrap();
    assert!(client.asset_details(&picture).await.is_ok(), "held, not deleted yet");
    let journal_path = state.join("renames").join(format!("{picture}.json"));
    let mut journal: serde_json::Value = serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    journal["step"] = serde_json::json!("purged");
    std::fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    let new_id = cimx::rename::rename(&client, &state, &picture, &name, cimx::rename::Options::default()).await.unwrap();
    assert_ne!(new_id, picture);
    assert!(matches!(client.asset_details(&picture).await, Err(immich_api::ApiError::NotFound)), "the old picture is gone for good");
    let after = client.asset_details(&new_id).await.unwrap();
    assert_eq!(after.original_file_name, name);
    let carried = cimx::rename::record(&client, &new_id).await.unwrap();
    assert_eq!(cimx::rename::compare(&before, &carried, &picture, &new_id), Vec::<String>::new(), "everything carried");
    let link_after = client.shared_link(&link.id).await.unwrap();
    assert_eq!((link_after.key.expose(), link_after.slug.as_deref()), (link.key.expose(), link.slug.as_deref()), "the share link keeps its key and slug");
    assert!(link_after.assets.iter().any(|asset| asset.id == new_id));
    assert!(cimx::rename::unfinished(&state).is_empty());

    // Stopped after the delete, before the upload: the rename resumes from the held original. This picture is
    // archived: refused while any memory exists (its memories cannot be read off the timeline), carried once none does.
    let second = upload(&client, &run, "second").await;
    settle(&client).await;
    client
        .update_asset(&second, &AssetChanges { description: Some("Words to keep.".into()), visibility: Some(immich_api::Visibility::Archive), ..AssetChanges::default() })
        .await
        .unwrap();
    settle(&client).await;
    assert!(cimx::rename::preflight(&client, &second, "x.png").await.unwrap().is_err(), "archived, and a memory exists");
    for existing in client.memories(&immich_api::MemoryFilter::default()).await.unwrap() {
        client.raw_json("DELETE", &["memories", &existing.id], &[], None).await.unwrap();
    }
    let second_before = cimx::rename::record(&client, &second).await.unwrap();
    let second_name = format!("second_{run}.png");
    cimx::rename::rename(&client, &state, &second, &second_name, stop(cimx::rename::Step::Deleted)).await.unwrap();
    assert_eq!(cimx::rename::unfinished(&state).len(), 1, "journalled as unfinished");
    let second_new = cimx::rename::rename(&client, &state, &second, &second_name, cimx::rename::Options::default()).await.unwrap();
    let second_after = cimx::rename::record(&client, &second_new).await.unwrap();
    assert_eq!(cimx::rename::compare(&second_before, &second_after, &second, &second_new), Vec::<String>::new());
    assert_eq!(second_after.description.as_deref(), Some("Words to keep."));
    assert_eq!(second_after.visibility, Some(serde_json::json!("archive")), "the visibility carried");
}

/// The pictures not in the trash whose file name is `name`.
async fn named(client: &Client, name: &str) -> Vec<String> {
    read_library(client, cimx::declaration::Media::Image, false).await.unwrap().pictures.iter().filter(|(_, picture)| picture.asset.original_file_name == name).map(|(id, _)| id.clone()).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn saving_over_a_picture_makes_a_new_version_that_carries_its_items_and_trashes_the_old_one() {
    use immich_api::{AssetChanges, NewAlbum, NewSharedLink};
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let (top, device) = (format!("cxover{run}"), format!("cxoverdev{run}"));
    let declaration = Declaration::parse(&format!("[kinds.device]\ntags = [\"{device}\"]\n[[folders]]\nname = \"{top}\"\nlevels = [\"device\"]\nduplicates = \"refuse\"\n")).unwrap();
    let state = std::env::temp_dir().join(format!("cimx-contract-over-{run}"));
    let drive = Drive::new(declaration.clone(), client.clone(), &state).unwrap();
    let deep = vec![top_key(&declaration.folders[0]), tag_key(&device)];
    let name = format!("over-{run}.png");
    let modified = chrono::Utc::now();

    assert_eq!(drive.store(&deep, &unique_png(&format!("{run}-v1")), &name, modified).await, Ok(Stored::Placed));
    settle(&client).await;
    let first = named(&client, &name).await.remove(0);
    client.update_asset(&first, &AssetChanges { description: Some("Kept words.".into()), rating: Some(Some(3)), favorite: Some(true), ..AssetChanges::default() }).await.unwrap();
    settle(&client).await;
    let album = client.create_album(&NewAlbum { name: format!("cxoveralbum{run}"), asset_ids: vec![first.clone()], ..NewAlbum::default() }).await.unwrap();
    let link = client.create_shared_link(&NewSharedLink::to_assets(std::slice::from_ref(&first))).await.unwrap();

    // Saved again under the same name, new bytes: a new version (by the name the layout holds), in a folder that
    // refuses duplicates. The album is placed in the device folder, so the picture shows inside the album's folder.
    let in_album = [deep.clone(), vec![format!("a:{}", album.id)]].concat();
    assert!(drive.read_now().await);
    assert_eq!(drive.store(&in_album, &unique_png(&format!("{run}-v2")), &name, modified).await, Ok(Stored::Placed));
    settle(&client).await;
    let versions = named(&client, &name).await;
    assert_eq!(versions.len(), 1, "one picture of that name outside the trash: {versions:?}");
    let second = versions[0].clone();
    assert_ne!(second, first);
    assert!(client.asset_details(&first).await.unwrap().is_trashed, "the old version is in the trash, not purged");
    let carried = client.asset_details(&second).await.unwrap();
    let exif = carried.exif.clone().unwrap_or_default();
    assert_eq!((exif.description.as_deref(), exif.rating, carried.is_favorite), (Some("Kept words."), Some(3), true));
    let tags = drive_tags(&client, &second).await;
    assert!(tags.contains(&top) && tags.contains(&device), "the folder's tags: {tags:?}");
    let albums = client.albums_where(&immich_api::AlbumFilter { containing_asset: Some(second.clone()), ..immich_api::AlbumFilter::default() }).await.unwrap();
    assert!(albums.iter().any(|candidate| candidate.id == album.id), "the album carried");
    assert!(client.shared_link(&link.id).await.unwrap().assets.iter().any(|asset| asset.id == second), "the share link carried");

    // The same bytes saved again change nothing.
    let same = std::env::temp_dir().join(format!("cimx-contract-same-{run}.png"));
    client.download_original(&second, &same).await.unwrap();
    assert!(drive.read_now().await);
    assert_eq!(drive.store(&in_album, &same, &name, modified).await, Ok(Stored::Placed));
    assert_eq!(named(&client, &name).await, std::slice::from_ref(&second));

    // The mount names the picture it showed (a shown name may differ from the file name): the new version keeps the
    // picture's own file name.
    drive.replacing(&deep, "shown_b.png", &second);
    assert_eq!(drive.store(&deep, &unique_png(&format!("{run}-v3")), "shown_b.png", modified).await, Ok(Stored::Placed));
    settle(&client).await;
    let third = named(&client, &name).await;
    assert_eq!(third.len(), 1);
    assert_ne!(third[0], second);
    assert!(named(&client, "shown_b.png").await.is_empty());
    assert!(client.asset_details(&second).await.unwrap().is_trashed);

    client.delete_shared_link(&link.id).await.unwrap();
    client.delete_album(&album.id).await.unwrap();
    for tag in client.tags().await.unwrap().into_iter().filter(|tag| [&top, &device].contains(&&tag.value)) {
        client.delete_tag(&tag.id).await.unwrap();
    }
}

async fn drive_tags(client: &Client, id: &str) -> Vec<String> {
    client.asset_details(id).await.unwrap().tags.iter().map(|tag| tag.value.clone()).collect()
}

/// Make a second account on the disposable server; its id.
async fn second_account(client: &Client, run: &str) -> String {
    let body = serde_json::json!({"email": format!("other{run}@example.org"), "password": "cimxtestother", "name": format!("Other {run}")});
    client.raw_json("POST", &["admin", "users"], &[], Some(&body)).await.unwrap()["id"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_rename_is_refused_where_other_accounts_may_hold_marks_and_the_drive_renames_through_the_helper() {
    use immich_api::NewAlbum;
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let other = second_account(&client, &run).await;
    let picture = upload(&client, &run, "shared").await;
    settle(&client).await;
    let album = client.create_album(&NewAlbum { name: format!("cxshare{run}"), asset_ids: vec![picture.clone()], ..NewAlbum::default() }).await.unwrap();
    let name = format!("shared_{run}.png");
    assert_eq!(cimx::rename::preflight(&client, &picture, &name).await.unwrap(), Ok(()), "nobody else can see it yet");

    // A member of its album may hold favourites, comments or likes on it.
    let members = serde_json::json!({"albumUsers": [{"userId": other, "role": "editor"}]});
    client.raw_json("PUT", &["albums", &album.id, "users"], &[], Some(&members)).await.unwrap();
    let refusal = cimx::rename::preflight(&client, &picture, &name).await.unwrap().unwrap_err();
    assert!(refusal.0.contains("shared"), "{refusal}");
    client.raw_json("DELETE", &["albums", &album.id, "user", &other], &[], None).await.unwrap();
    assert_eq!(cimx::rename::preflight(&client, &picture, &name).await.unwrap(), Ok(()));

    // A partner sees the whole library.
    let partner = serde_json::json!({"sharedWithId": other});
    if client.raw_json("POST", &["partners"], &[], Some(&partner)).await.is_err() {
        client.raw_json("POST", &["partners", &other], &[], None).await.unwrap();
    }
    let refusal = cimx::rename::preflight(&client, &picture, &name).await.unwrap().unwrap_err();
    assert!(refusal.0.contains("partner"), "{refusal}");
    client.raw_json("DELETE", &["partners", &other], &[], None).await.unwrap();

    // Through the drive: without a helper a rename is refused; with one, the preflight's refusal reaches the program,
    // and an accepted rename is done by the helper.
    let top = format!("cxren{run}");
    let file = std::env::temp_dir().join(format!("cimx-contract-renames-{run}.toml"));
    std::fs::write(&file, format!("[[folders]]\nname = \"{top}\"\n")).unwrap();
    let declaration = Declaration::read(&file).unwrap();
    let drive_state = std::env::temp_dir().join(format!("cimx-contract-renames-drive-{run}"));
    let without = cimx::drive::extension(&file, client.clone(), &drive_state, None).unwrap();
    assert!(matches!(without.rename_file(&[], &picture, &name).await, Err(StoreError::Refused(_))));
    let helper_state = std::env::temp_dir().join(format!("cimx-contract-renames-helper-{run}"));
    std::fs::create_dir_all(&helper_state).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let helper = tokio::spawn(cimx::keep::serve(listener, client.clone(), vec![declaration], std::time::Duration::from_secs(60), None, Some(helper_state.clone()), false));
    let with = cimx::drive::extension(&file, client.clone(), &drive_state, Some(format!("http://{address}"))).unwrap();
    assert!(matches!(with.rename_file(&[], &picture, "another type.jpg").await, Err(StoreError::Refused(reason)) if reason.contains("file type")));
    with.rename_file(&[], &picture, &name).await.unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    let renamed = loop {
        let found = named(&client, &name).await;
        if !found.is_empty() && cimx::rename::unfinished(&helper_state).is_empty() {
            break found[0].clone();
        }
        assert!(std::time::Instant::now() < deadline, "not renamed within three minutes");
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    };
    assert!(matches!(client.asset_details(&picture).await, Err(immich_api::ApiError::NotFound)), "the old picture is gone for good");
    let albums = client.albums_where(&immich_api::AlbumFilter { containing_asset: Some(renamed.clone()), ..immich_api::AlbumFilter::default() }).await.unwrap();
    assert!(albums.iter().any(|candidate| candidate.id == album.id), "its album carried");
    helper.abort();

    client.delete_album(&album.id).await.unwrap();
    client.raw_json("DELETE", &["admin", "users", &other], &[], Some(&serde_json::json!({"force": true}))).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_helper_gives_machine_named_files_their_composed_names_and_never_renames_a_persons_name() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
    let (url, _calls) = fake_model().await;
    let declaration = Declaration::parse(&format!(
        "[[folders]]\nname = \"cxn{run}\"\n[describe]\nendpoints = [\"local\"]\nlocal = {{ url = \"{url}\", model = \"fake\" }}\n"
    ))
    .unwrap();
    let (machine_name, persons_name) = (format!("IMG_{millis}.png"), "lake cabin.png".to_owned());
    let mut ids = Vec::new();
    for (index, file_name) in [&machine_name, &persons_name].into_iter().enumerate() {
        let file = unique_png(&format!("{run}-names-{index}"));
        match client.upload_asset(&file, file_name, chrono::Utc::now(), chrono::Utc::now()).await.unwrap() {
            UploadOutcome::Created(id) => ids.push(id),
            other => panic!("{other:?}"),
        }
    }
    let state = std::env::temp_dir().join(format!("cimx-contract-names-{run}"));
    std::fs::create_dir_all(&state).unwrap();
    let endpoints = cimx::describe::Endpoints { order: declaration.describe.endpoints.clone(), local: declaration.describe.local.clone(), workers: None };
    let describer = std::sync::Arc::new(cimx::keep::Describer { state: state.clone(), endpoints });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let helper = tokio::spawn(cimx::keep::serve(listener, client.clone(), vec![declaration], std::time::Duration::from_secs(60), Some(describer), Some(state.clone()), false));
    let wake = || async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        stream.write_all(b"POST / HTTP/1.1\r\nHost: keeper\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 202"), "{answer}");
    };
    // Woken until the machine-named picture is renamed to its composed name (the fake model's keywords: mountains,
    // lake), as the rename's journal records it.
    let journal_path = state.join("renames").join(format!("{}.json", ids[0]));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    let renamed = loop {
        wake().await;
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        let journal: Option<serde_json::Value> = std::fs::read(&journal_path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
        if let Some(journal) = journal.filter(|journal| journal["step"] == "done") {
            assert!(journal["new_name"].as_str().unwrap().starts_with("mountains_lake"), "{journal}");
            break journal["new_id"].as_str().unwrap().to_owned();
        }
        assert!(std::time::Instant::now() < deadline, "no machine name applied within three minutes");
    };
    assert!(client.asset_details(&renamed).await.unwrap().original_file_name.starts_with("mountains_lake"));
    assert!(matches!(client.asset_details(&ids[0]).await, Err(immich_api::ApiError::NotFound)), "renamed for real");
    assert_ne!(renamed, ids[0]);
    assert!(cimx::describe::described(&state).contains(&renamed), "the describing record follows the new id");
    assert_eq!(client.asset_details(&ids[1]).await.unwrap().original_file_name, persons_name, "a person's name stays");
    helper.abort();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_library_last_read_is_kept_for_a_restart_while_the_server_cannot_be_reached() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let (top, device) = (format!("cxkept{run}"), format!("cxdev{run}"));
    let declaration = Declaration::parse(&format!("[kinds.device]\ntags = [\"{device}\"]\n[[folders]]\nname = \"{top}\"\nlevels = [\"device\"]\n")).unwrap();
    let state = std::env::temp_dir().join(format!("cimx-contract-kept-{run}"));
    let deep = vec![top_key(&declaration.folders[0]), tag_key(&device)];
    let name = format!("kept-{run}.png");
    let drive = Drive::new(declaration.clone(), client.clone(), &state).unwrap();
    assert_eq!(drive.store(&deep, &unique_png(&run), &name, chrono::Utc::now()).await, Ok(Stored::Placed));
    settle(&client).await;

    // A read of the library keeps it in the state folder.
    assert!(drive.read_now().await);
    let listed = drive.list(&deep).await.unwrap();
    assert!(listed.assets.iter().any(|asset| asset.original_file_name == name), "the picture is listed");
    assert!(state.join("layout-cache.json").is_file());

    // A new run with the server unreachable lists the same picture, and refuses what needs the server.
    let unreachable = Client::new("http://127.0.0.1:9", Some(Credential::ApiKey("unused".into())), "cimx/contract-tests").unwrap();
    let restarted = Drive::new(declaration, unreachable, &state).unwrap();
    let offline = restarted.list(&deep).await.unwrap();
    assert!(offline.assets.iter().any(|asset| asset.original_file_name == name), "listed from the kept library");
    restarted.connection(false);
    let id = offline.assets.iter().find(|asset| asset.original_file_name == name).unwrap().id.clone();
    assert!(matches!(restarted.remove(&deep, &id).await, Err(StoreError::Source(immich_mount_core::source::SourceError::Offline(_)))));

    for tag in client.tags().await.unwrap().into_iter().filter(|tag| [&top, &device].contains(&&tag.value)) {
        client.delete_tag(&tag.id).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn themes_are_proposed_from_the_described_words_and_only_declared_values_are_given() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let (top, theme) = (format!("cxthemes{run}"), format!("glacier{}", run.chars().filter(char::is_ascii_alphabetic).collect::<String>()));
    let folder_tag = client.upsert_tags(std::slice::from_ref(&top)).await.unwrap().remove(0);
    let mut ids = Vec::new();
    for index in 0..3 {
        ids.push(upload(&client, &run, &format!("theme{index}")).await);
    }
    settle(&client).await;
    client.tag_assets_with(std::slice::from_ref(&folder_tag.id), &ids).await.unwrap();
    // Records as the describing step keeps them: two pictures name the theme's word, one does not.
    for (index, id) in ids.iter().enumerate() {
        let keywords = if index < 2 { serde_json::json!([theme.clone(), "ice"]) } else { serde_json::json!(["kitchen"]) };
        let record = serde_json::json!({
            "v": 1, "prompt": "p1", "model": "test", "category": top, "category_found": null, "text_only": false, "facts": "",
            "answer": {"caption": "A test.", "keywords": keywords}, "parts": {}, "name": null, "wrote": null, "from": null,
            "status": "ok", "attempts": 1, "neurons": 0.0, "at": ""
        });
        client.set_asset_metadata(id, &[(cimx::describe::METADATA_KEY.to_owned(), record)]).await.unwrap();
    }
    settle(&client).await;
    let state = std::env::temp_dir().join(format!("cimx-contract-themes-{run}"));
    let proposed = Declaration::parse(&format!("[kinds.theme]\ntags = []\n[[folders]]\nname = \"{top}\"\nlevels = [\"theme\"]\ngaps = \"skip\"\n[[themes]]\nfolder = \"{top}\"\nkind = \"theme\"\n")).unwrap();
    let library = read_library(&client, cimx::declaration::Media::Image, false).await.unwrap();
    let proposal = cimx::themes::make(&client, &proposed, &library, &state, &proposed.themes[0]).await.unwrap();
    assert_eq!(proposal.described, 3);
    assert_eq!(proposal.values.iter().map(|value| (value.value.as_str(), value.pictures)).collect::<Vec<_>>(), [(theme.as_str(), 2)]);
    let nothing = cimx::themes::adopt(&client, &proposed, &library, &state, &proposed.themes[0], true).await.unwrap();
    assert!(nothing.tag.is_empty(), "a value only proposed is never given");
    assert!(client.tags().await.unwrap().iter().all(|tag| tag.value != theme), "no tag made");

    // Declared by a person: the two pictures get it.
    let adopted = Declaration::parse(&format!("[kinds.theme]\ntags = [\"{theme}\"]\n[[folders]]\nname = \"{top}\"\nlevels = [\"theme\"]\ngaps = \"skip\"\n[[themes]]\nfolder = \"{top}\"\nkind = \"theme\"\n")).unwrap();
    let given = cimx::themes::adopt(&client, &adopted, &library, &state, &adopted.themes[0], true).await.unwrap();
    assert_eq!(given.tag[&theme].len(), 2);
    settle(&client).await;
    for (index, id) in ids.iter().enumerate() {
        assert_eq!(drive_tags(&client, id).await.contains(&theme), index < 2, "picture {index}");
    }
    for tag in client.tags().await.unwrap().into_iter().filter(|tag| [&top, &theme].contains(&&tag.value)) {
        client.delete_tag(&tag.id).await.unwrap();
    }
}

#[tokio::test]
#[ignore]
async fn the_retirement_proof_finds_what_the_gallery_lacks_by_checksum() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let folder = std::env::temp_dir().join(format!("cimx-contract-retire-{run}"));
    std::fs::create_dir_all(folder.join("old")).unwrap();
    let (kept, missing) = (unique_png(&format!("{run}-kept")), unique_png(&format!("{run}-missing")));
    std::fs::copy(&kept, folder.join("old/another name.png")).unwrap();
    std::fs::copy(&missing, folder.join("missing.png")).unwrap();
    std::fs::write(folder.join("notes.txt"), b"not a picture").unwrap();
    let id = match client.upload_asset(&kept, &format!("kept-{run}.png"), chrono::Utc::now(), chrono::Utc::now()).await.unwrap() {
        UploadOutcome::Created(id) => id,
        other => panic!("{other:?}"),
    };
    let proof = cimx::retire::prove(&client, &folder).await.unwrap();
    assert_eq!((proof.media, proof.kept), (2, 1), "kept by its bytes, whatever its name");
    assert_eq!(proof.missing, [folder.join("missing.png")]);
    assert_eq!(proof.not_media, [folder.join("notes.txt")]);
    assert!(!proof.complete());
    client.delete_assets(std::slice::from_ref(&id), false).await.unwrap();
    let trashed = cimx::retire::prove(&client, &folder).await.unwrap();
    assert_eq!(trashed.trashed, [folder.join("old/another name.png")], "in the trash only: not kept");
}

/// Upload a new picture named `name` and give it these tags, made where the server lacks them; its id.
async fn tagged_picture(client: &Client, run: &str, name: &str, tags: &[&String]) -> String {
    let id = match client.upload_asset(&unique_png(&format!("{run}-{name}")), name, chrono::Utc::now(), chrono::Utc::now()).await.unwrap() {
        UploadOutcome::Created(id) => id,
        other => panic!("a new picture expected, got {other:?}"),
    };
    let values: Vec<String> = tags.iter().map(|tag| tag.to_string()).collect();
    let ids: Vec<String> = client.upsert_tags(&values).await.unwrap().into_iter().map(|tag| tag.id).collect();
    client.tag_assets_with(&ids, std::slice::from_ref(&id)).await.unwrap();
    settle(client).await;
    id
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_declared_folder_whose_tag_is_missing_lists_empty_and_its_first_file_makes_the_tag() {
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    // A Gallery before `cimx apply`: one top folder's tags exist and hold a picture; another lacks its own tag but has
    // its level's; a third lacks its tag and declares a kind without values.
    let (kept, partial, lacking, app) = (format!("cxhas{run}"), format!("cxpart{run}"), format!("cxlacks{run}"), format!("cxapp{run}"));
    let declaration = Declaration::parse(&format!(
        "[kinds.app]\ntags = [\"{app}\"]\n[kinds.field]\ntags = []\n\
         [[folders]]\nname = \"{kept}\"\nlevels = [\"app\"]\ncomplete = true\n\
         [[folders]]\nname = \"{partial}\"\nlevels = [\"app\"]\n\
         [[folders]]\nname = \"{lacking}\"\nlevels = [\"field\"]\n"
    ))
    .unwrap();
    let name = format!("has-{run}.png");
    let picture = tagged_picture(&client, &run, &name, &[&kept, &app]).await;
    let state = std::env::temp_dir().join(format!("cimx-contract-lacking-{run}"));
    let drive = Drive::new(declaration.clone(), client.clone(), &state).unwrap();
    let [kept_key, partial_key, lacking_key]: [String; 3] = declaration.folders.iter().map(top_key).collect::<Vec<_>>().try_into().unwrap();

    // Every declared folder lists, whether its tag exists or not: before the library is read, and after.
    let root = drive.list(&[]).await.unwrap();
    assert_eq!(root.folders.len(), 3);
    for folder in &root.folders {
        drive.list(std::slice::from_ref(&folder.key)).await.unwrap_or_else(|error| panic!("{} before the read: {error}", folder.name));
    }
    assert!(drive.read_now().await);
    for folder in &root.folders {
        drive.list(std::slice::from_ref(&folder.key)).await.unwrap_or_else(|error| panic!("{} after the read: {error}", folder.name));
    }
    let in_kept = drive.list(&[kept_key.clone(), tag_key(&app)]).await.unwrap();
    assert_eq!(in_kept.assets.iter().map(|asset| asset.id.clone()).collect::<Vec<_>>(), std::slice::from_ref(&picture));
    let in_partial = drive.list(&[partial_key.clone(), tag_key(&app)]).await.unwrap();
    assert!(in_partial.assets.is_empty(), "the level's tag exists, the folder's does not: empty");
    let in_lacking = drive.list(std::slice::from_ref(&lacking_key)).await.unwrap();
    assert!(in_lacking.assets.is_empty() && in_lacking.folders.is_empty());
    assert!(!client.tags().await.unwrap().iter().any(|tag| tag.value == lacking), "listing makes no tag");

    // The first file saved into it makes the tag, and shows there.
    let saved = format!("first-{run}.png");
    assert_eq!(drive.store(std::slice::from_ref(&lacking_key), &unique_png(&format!("{run}-lacking")), &saved, chrono::Utc::now()).await, Ok(Stored::Placed));
    assert!(client.tags().await.unwrap().iter().any(|tag| tag.value == lacking), "the first file made the tag");
    settle(&client).await;
    assert!(drive.read_now().await);
    let in_lacking = drive.list(std::slice::from_ref(&lacking_key)).await.unwrap();
    assert!(in_lacking.assets.iter().any(|asset| asset.original_file_name == saved));

    for tag in client.tags().await.unwrap().into_iter().filter(|tag| [&kept, &partial, &lacking, &app].contains(&&tag.value)) {
        client.delete_tag(&tag.id).await.unwrap();
    }
}

/// A proxy to the server that holds an answer back by `delay` whenever the server has been quiet a moment, so every
/// read of the library takes longer than a visit waits, as a Gallery far away reading a large library does.
async fn slow_proxy(delay: std::time::Duration) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let url = env("IMMICH_URL");
    let upstream = url.trim_start_matches("http://").trim_end_matches('/').to_owned();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((caller, _)) = listener.accept().await {
            let upstream = upstream.clone();
            tokio::spawn(async move {
                let Ok(server) = tokio::net::TcpStream::connect(&upstream).await else { return };
                let (mut caller_reads, mut caller_writes) = caller.into_split();
                let (mut server_reads, mut server_writes) = server.into_split();
                tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut caller_reads, &mut server_writes).await;
                });
                let mut buffer = vec![0u8; 64 * 1024];
                let mut last: Option<std::time::Instant> = None;
                while let Ok(count) = server_reads.read(&mut buffer).await {
                    if count == 0 {
                        break;
                    }
                    if last.is_none_or(|at| at.elapsed() > std::time::Duration::from_millis(200)) {
                        tokio::time::sleep(delay).await;
                    }
                    if caller_writes.write_all(&buffer[..count]).await.is_err() {
                        break;
                    }
                    last = Some(std::time::Instant::now());
                }
            });
        }
    });
    format!("http://{address}")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_slow_server_never_makes_a_visit_an_error_and_the_read_shows_when_it_lands() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let (top, device) = (format!("cxslow{run}"), format!("cxslowdev{run}"));
    let declaration = Declaration::parse(&format!("[kinds.device]\ntags = [\"{device}\"]\n[[folders]]\nname = \"{top}\"\nlevels = [\"device\"]\n")).unwrap();
    let name = format!("slow-{run}.png");
    let picture = tagged_picture(&client, &run, &name, &[&top, &device]).await;
    let slow = Client::new(&slow_proxy(Duration::from_secs(4)).await, Some(Credential::ApiKey(env("IMMICH_API_KEY_FULL"))), "cimx/contract-tests").unwrap();
    let state = std::env::temp_dir().join(format!("cimx-contract-slow-{run}"));
    let drive = Drive::new(declaration.clone(), slow, &state).unwrap();
    let laid_out = Arc::new(AtomicUsize::new(0));
    let told = laid_out.clone();
    drive.when_laid_out(Arc::new(move || {
        told.fetch_add(1, Ordering::SeqCst);
    }));
    let deep = vec![top_key(&declaration.folders[0]), tag_key(&device)];

    // Nothing read yet, the server slow: the folders answer within moments, empty, and no visit is an error.
    for path in [vec![top_key(&declaration.folders[0])], deep.clone()] {
        let started = Instant::now();
        let listing = drive.list(&path).await.unwrap();
        assert!(listing.assets.is_empty());
        assert!(started.elapsed() < Duration::from_secs(3), "{path:?} took {:?}", started.elapsed());
    }
    // The read goes on in the background; when it lands the mount is told, and the next visit shows the picture at once.
    let deadline = Instant::now() + Duration::from_secs(180);
    while laid_out.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the read never landed");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let started = Instant::now();
    let listing = drive.list(&deep).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1), "a fresh layout answers at once: {:?}", started.elapsed());
    assert!(listing.assets.iter().any(|asset| asset.id == picture), "the picture shows once the read landed");

    for tag in client.tags().await.unwrap().into_iter().filter(|tag| [&top, &device].contains(&&tag.value)) {
        client.delete_tag(&tag.id).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn after_a_restart_with_a_slow_server_the_first_listing_is_the_one_before_the_restart() {
    use std::time::{Duration, Instant};
    let client = client();
    let run = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
    let (top, device) = (format!("cxrestart{run}"), format!("cxrestartdev{run}"));
    let declaration = Declaration::parse(&format!("[kinds.device]\ntags = [\"{device}\"]\n[[folders]]\nname = \"{top}\"\nlevels = [\"device\"]\n")).unwrap();
    let name = format!("restart-{run}.png");
    let picture = tagged_picture(&client, &run, &name, &[&top, &device]).await;
    let album = client.create_album(&immich_api::NewAlbum { name: format!("cxrestartalbum{run}"), asset_ids: vec![picture.clone()], ..immich_api::NewAlbum::default() }).await.unwrap();
    let state = std::env::temp_dir().join(format!("cimx-contract-restart-{run}"));
    let deep = vec![top_key(&declaration.folders[0]), tag_key(&device)];
    let in_album = [deep.clone(), vec![format!("a:{}", album.id)]].concat();
    let shown = |listing: &immich_mount_core::tree::ExtensionListing| {
        (listing.folders.iter().map(|folder| folder.name.clone()).collect::<Vec<_>>(), listing.assets.iter().map(|asset| asset.id.clone()).collect::<Vec<_>>())
    };

    // The run before the restart reads the library and keeps it.
    let before = Drive::new(declaration.clone(), client.clone(), &state).unwrap();
    assert!(before.read_now().await);
    let listed_before = [shown(&before.list(&deep).await.unwrap()), shown(&before.list(&in_album).await.unwrap())];
    assert_eq!(listed_before[1].1, std::slice::from_ref(&picture));
    drop(before);

    // Restarted with a slow server: the first listings are the ones before, at once.
    let slow = Client::new(&slow_proxy(Duration::from_secs(4)).await, Some(Credential::ApiKey(env("IMMICH_API_KEY_FULL"))), "cimx/contract-tests").unwrap();
    let after = Drive::new(declaration.clone(), slow, &state).unwrap();
    let started = Instant::now();
    let listed_after = [shown(&after.list(&deep).await.unwrap()), shown(&after.list(&in_album).await.unwrap())];
    assert!(started.elapsed() < Duration::from_secs(1), "no visit waits for the read: {:?}", started.elapsed());
    assert_eq!(listed_after, listed_before);

    client.delete_album(&album.id).await.unwrap();
    for tag in client.tags().await.unwrap().into_iter().filter(|tag| [&top, &device].contains(&&tag.value)) {
        client.delete_tag(&tag.id).await.unwrap();
    }
}
