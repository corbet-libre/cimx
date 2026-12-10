//! Contract tests: cimx against a real, disposable Immich server, such as the one `lab/immich-server/ci.sh` starts.
//!
//! They create tags, tag two pictures and delete the tags again, so they refuse to run unless the server is declared
//! disposable. All `#[ignore]`d:
//!
//! ```sh
//! set -a; . lab/immich-server/.env.local; set +a
//! CIMX_DISPOSABLE=1 cargo test -p cimx --test contract -- --ignored --test-threads=1
//! ```
//!
//! Environment: `IMMICH_URL`, `IMMICH_API_KEY_FULL`, `CIMX_DISPOSABLE=1`.

use cimx::declaration::Declaration;
use cimx::gallery::{create_tags, missing_tags, read_library};
use cimx::layout::{build, tag_key, top_key};
use immich_api::{AssetQuery, Client, Credential};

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
