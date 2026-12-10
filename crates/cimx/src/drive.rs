//! The mount's side: the declared tree as the root of the drive, read-only.
//!
//! The library is read whole and laid out at once, then kept for a freshness window; folder visits in that time cost
//! no request. A change the mount's poll sees, or the window running out, makes the next visit read it again. The
//! root's folders come from the declaration alone, so the root opens without the server.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use immich_api::Client;
use immich_mount_core::immich::source_error;
use immich_mount_core::source::SourceError;
use immich_mount_core::tree::{ExtensionListing, TreeExtension};

use crate::declaration::Declaration;
use crate::gallery::read_library;
use crate::layout::{build, Layout, Library};

/// How long a read library is laid out from before it is read again.
const FRESHNESS: Duration = Duration::from_secs(10 * 60);

/// The extension the mount's tree is given for `layout.file`.
pub fn extension(declaration_file: &Path, client: Client) -> anyhow::Result<Arc<dyn TreeExtension>> {
    let declaration = Declaration::read(declaration_file)?;
    Ok(Arc::new(Drive::new(declaration, client)))
}

/// The library laid out.
struct Built {
    library: Library,
    layout: Layout,
}

pub struct Drive {
    declaration: Declaration,
    client: Client,
    built: Mutex<Option<(Instant, Arc<Built>)>>,
    /// One read of the library at a time; visits during it wait for it.
    reading: tokio::sync::Mutex<()>,
}

impl Drive {
    pub fn new(declaration: Declaration, client: Client) -> Drive {
        Drive { declaration, client, built: Mutex::new(None), reading: tokio::sync::Mutex::new(()) }
    }

    fn fresh(&self) -> Option<Arc<Built>> {
        let built = self.built.lock().expect("layout lock");
        built.as_ref().filter(|(at, _)| at.elapsed() < FRESHNESS).map(|(_, built)| built.clone())
    }

    async fn built(&self) -> Result<Arc<Built>, SourceError> {
        if let Some(built) = self.fresh() {
            return Ok(built);
        }
        let _turn = self.reading.lock().await;
        if let Some(built) = self.fresh() {
            return Ok(built);
        }
        let library = read_library(&self.client, false).await.map_err(source_error)?;
        let layout = build(&self.declaration, &library);
        let built = Arc::new(Built { library, layout });
        *self.built.lock().expect("layout lock") = Some((Instant::now(), built.clone()));
        Ok(built)
    }
}

impl TreeExtension for Drive {
    fn list<'a>(&'a self, path: &'a [String]) -> BoxFuture<'a, Result<ExtensionListing, SourceError>> {
        Box::pin(async move {
            if path.is_empty() {
                let root = build(&self.declaration, &Library::default());
                return Ok(ExtensionListing { folders: root.listings[path].folders.clone(), assets: Vec::new() });
            }
            let built = self.built().await?;
            let listing = built.layout.listings.get(path).ok_or(SourceError::NotFound)?;
            let assets = listing.assets.iter().map(|id| built.library.pictures[id].asset.clone()).collect();
            Ok(ExtensionListing { folders: listing.folders.clone(), assets })
        })
    }

    fn forget(&self) {
        *self.built.lock().expect("layout lock") = None;
    }
}
