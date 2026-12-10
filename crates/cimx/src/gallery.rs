//! Reading the library from Immich for the layout, and creating the declared tags.
//!
//! Search answers carry no tags, so the pictures are read per tag: one paged search for each tag of the user's, and
//! one for each album. Reads only, apart from [`create_tags`].

use std::collections::{BTreeSet, HashSet};

use futures_util::{StreamExt, TryStreamExt};
use immich_api::{ApiError, AssetQuery, Client, Visibility};
use immich_mount_core::model::Asset;

use crate::declaration::Declaration;
use crate::layout::{AlbumInfo, Library, Picture};

/// The largest page Immich serves.
const PAGE_SIZE: u32 = 1000;
/// Searches in flight at once.
const PARALLEL: usize = 4;

/// Whether an Asset belongs in the tree at all: not in the trash, not hidden or locked away.
fn is_shown(asset: &immich_api::Asset) -> bool {
    !asset.is_trashed && matches!(asset.visibility, Visibility::Timeline | Visibility::Archive)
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

async fn search(client: &Client, query: AssetQuery) -> Result<Vec<Asset>, ApiError> {
    Ok(client.search_all_assets(&query, PAGE_SIZE).await?.into_iter().filter(is_shown).map(to_asset).collect())
}

/// The library as the layout needs it: every picture carrying a tag of the user's, with those tags, and every album
/// with its pictures. With `everything`, also the pictures without any tag, which only the hunt needs.
pub async fn read_library(client: &Client, everything: bool) -> Result<Library, ApiError> {
    let me = client.me().await.ok().map(|me| me.id);
    let tags = client.tags().await?;
    let tag_list: Vec<(String, String)> = tags.iter().map(|tag| (tag.id.clone(), tag.value.clone())).collect();
    let tagged: Vec<(String, Vec<Asset>)> = futures_util::stream::iter(tags)
        .map(|tag| async move {
            let query = AssetQuery { tag_ids: Some(vec![tag.id]), ..AssetQuery::default() };
            Ok::<_, ApiError>((tag.value, search(client, query).await?))
        })
        .buffer_unordered(PARALLEL)
        .try_collect()
        .await?;
    let albums = client.albums().await?;
    let in_albums: Vec<(immich_api::Album, Vec<Asset>)> = futures_util::stream::iter(albums)
        .map(|album| async move {
            let query = AssetQuery { album_ids: Some(vec![album.id.clone()]), ..AssetQuery::default() };
            let assets = search(client, query).await?;
            Ok::<_, ApiError>((album, assets))
        })
        .buffer_unordered(PARALLEL)
        .try_collect()
        .await?;
    let all = if everything { search(client, AssetQuery::default()).await? } else { Vec::new() };

    let mut library = Library { tags: tag_list, ..Library::default() };
    for asset in all {
        library_entry(&mut library, asset);
    }
    for (value, assets) in tagged {
        for asset in assets {
            let id = asset.id.clone();
            library_entry(&mut library, asset);
            library.pictures.get_mut(&id).expect("just added").tags.insert(value.clone());
        }
    }
    for (album, assets) in in_albums {
        let asset_ids = assets.iter().map(|asset| asset.id.clone()).collect();
        for asset in assets {
            library_entry(&mut library, asset);
        }
        let foreign_owner = match (album.owner(), &me) {
            (Some(owner), Some(me)) if owner.id != *me => Some(owner.email.clone()),
            _ => None,
        };
        library.albums.push(AlbumInfo { id: album.id, name: album.name, created_at: album.created_at, foreign_owner, asset_ids });
    }
    library.albums.sort_by(|left, right| left.name.cmp(&right.name).then_with(|| left.id.cmp(&right.id)));
    Ok(library)
}

fn library_entry(library: &mut Library, asset: Asset) {
    library.pictures.entry(asset.id.clone()).or_insert_with(|| Picture { asset, tags: BTreeSet::new() });
}

/// The declared tags Immich does not have yet, in the declaration's order.
pub async fn missing_tags(client: &Client, declaration: &Declaration) -> Result<Vec<String>, ApiError> {
    let existing: HashSet<String> = client.tags().await?.into_iter().map(|tag| tag.value).collect();
    Ok(declaration.tags().into_iter().filter(|tag| !existing.contains(tag)).collect())
}

/// Create these tags; returns how many Immich made.
pub async fn create_tags(client: &Client, tags: &[String]) -> Result<usize, ApiError> {
    if tags.is_empty() {
        return Ok(0);
    }
    Ok(client.upsert_tags(tags).await?.len())
}
