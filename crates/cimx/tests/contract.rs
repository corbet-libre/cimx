//! Contract tests: cimx against a real, disposable Immich server, such as the one `lab/immich-server/ci.sh` starts.
//!
//! They create tags, albums and pictures, so they refuse to run unless the server is declared disposable. The upload
//! test needs the lab's fixture cache (`lab/immich-server/fixtures.sh`). All `#[ignore]`d:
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
use immich_api::{AssetQuery, Client, Credential};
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
    let pictures = client.search_assets(&AssetQuery::default(), 2, None).await.unwrap().assets;
    let (deep, shallow) = (pictures[0].id.clone(), pictures[1].id.clone());
    client.tag_assets_with(&[id_of(&top), id_of(&device)], std::slice::from_ref(&deep)).await.unwrap();
    client.tag_assets_with(&[id_of(&top)], std::slice::from_ref(&shallow)).await.unwrap();

    let library = read_library(&client, false).await.unwrap();
    let layout = build(&declaration, &library);
    let folder = top_key(&declaration.folders[0]);
    assert_eq!(layout.paths_of(&deep), [vec![folder.clone(), tag_key(&device)]]);
    assert_eq!(layout.paths_of(&shallow), [vec![folder.clone()]]);
    assert!(layout.listings[&vec![folder, tag_key(&other)]].assets.is_empty(), "a declared value shows, empty");

    for tag in [&top, &device, &other] {
        client.delete_tag(&id_of(tag)).await.unwrap();
    }
}

/// A JPEG from the lab's fixture cache with a unique trailer, so its checksum is new to the server.
fn unique_jpeg(nonce: &str) -> PathBuf {
    let cache = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../lab/immich-server/fixtures/cache");
    let source = std::fs::read_dir(&cache)
        .expect("the lab fixture cache exists after fixtures.sh")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|extension| extension == "jpg"))
        .expect("a JPEG in the fixture cache");
    let mut content = std::fs::read(source).unwrap();
    content.extend_from_slice(format!("cimx-contract-{nonce}").as_bytes());
    let path = std::env::temp_dir().join(format!("cimx-contract-{nonce}.jpg"));
    std::fs::write(&path, content).unwrap();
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
    let first = unique_jpeg(&format!("{run}-1"));
    let name = format!("first-{run}.jpg");
    let deep = vec![shots_key.clone(), tag_key(&device)];
    let (shots_only, pics_only) = (vec![shots_key.clone()], vec![pics_key.clone()]);
    assert_eq!(drive.store(&deep, &first, &name, modified).await, Ok(Stored::Placed));
    // The same bytes again: refused where the folder refuses duplicates, given the tags where it adds them.
    assert_eq!(drive.store(&shots_only, &first, "again.jpg", modified).await, Err(StoreError::Duplicate));
    assert_eq!(drive.store(&pics_only, &first, "again.jpg", modified).await, Ok(Stored::Placed));

    // A folder made in the tree is an album, made in Immich with its first picture, where it was made.
    let album_name = format!("Trip {run}");
    let part = drive.make_folder(&pics_only, &album_name).unwrap();
    let second = unique_jpeg(&format!("{run}-2"));
    assert_eq!(drive.store(&[pics_key.clone(), part], &second, &format!("second-{run}.jpg"), modified).await, Ok(Stored::Placed));

    let library = read_library(&client, false).await.unwrap();
    let layout = build(&declaration, &library);
    let id_named = |wanted: &str| library.pictures.iter().find(|(_, picture)| picture.asset.original_file_name == wanted).map(|(id, _)| id.clone()).unwrap();
    let first_id = id_named(&name);
    assert_eq!(layout.paths_of(&first_id), [pics_only.clone(), deep.clone()]);
    let album = library.albums.iter().find(|album| album.name == album_name).expect("the album was made");
    let second_id = id_named(&format!("second-{run}.jpg"));
    assert_eq!(album.asset_ids.len(), 1);
    assert_eq!(album.asset_ids[0], second_id);
    assert_eq!(layout.paths_of(&second_id), [vec![pics_key.clone(), format!("a:{}", album.id)]]);

    client.delete_album(&album.id).await.unwrap();
    for tag in client.tags().await.unwrap().into_iter().filter(|tag| [&shots, &pics, &device].contains(&&tag.value)) {
        client.delete_tag(&tag.id).await.unwrap();
    }
}
