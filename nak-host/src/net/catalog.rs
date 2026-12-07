//! The checks of a catalog body, run on a separate thread per body, and the rows of the catalog page built from it.
//! Every app this client reads passes its signature and the identity of the connection, or the whole catalog fails the
//! load. An app it cannot read, such as one of a newer ABI, is counted for the page before any check of its signature.

use std::sync::mpsc::Sender;
use std::thread;

use nak_abi::wire::{CatalogEntry, CatalogItem, parse_catalog};
use nak_transport::verify_signed_manifest;

use super::{
    CatalogApp, Fetched, FetchedCatalog, LoadError, LoadPayload, LoadResult, PublisherChain, WakeProxy, notify,
};

const THREAD_NAME: &str = "nak-catalog";

/// A ticket cancelled meanwhile does not find a View and is dropped.
// @PERF A catalog of 4 MiB holds about 20,000 entries, about a second of Ed25519, which stays off the network thread
pub(super) fn spawn_catalog_check(
    ticket: u64,
    body: Vec<u8>,
    publisher: PublisherChain,
    results: &Sender<LoadResult>,
    wake: &WakeProxy,
) -> Result<(), LoadError> {
    let results = results.clone();
    let wake = wake.clone();
    thread::Builder::new()
        .name(THREAD_NAME.to_owned())
        .spawn(move || {
            let outcome = verify_catalog(&body, publisher).map(Fetched::Catalog);
            let payload = LoadPayload::Load(outcome);
            notify(&results, &wake, LoadResult { ticket, payload });
        })
        .map(|_| ())
        .map_err(|error| LoadError::Io(error.to_string()))
}

fn verify_catalog(body: &[u8], publisher: PublisherChain) -> Result<FetchedCatalog, LoadError> {
    let refuse = |reason: String| LoadError::Protocol(format!("app catalog {reason}"));
    let catalog = parse_catalog(body).map_err(|error| refuse(format!("is invalid: {error:?}")))?;
    let mut apps = Vec::new();
    let mut hidden_apps = 0;
    for item in catalog.entries() {
        // @SECURITY A root app is served at `/`, so a catalog that lists one is refused
        if item.slug().is_empty() {
            return Err(refuse("lists an app without a slug".to_owned()));
        }
        let CatalogItem::Readable(entry) = item else {
            hidden_apps += 1;
            continue;
        };
        // @SECURITY A row shows a title and a description under a signature of the publisher that the connection proved
        let identity = verify_signed_manifest(&entry.header, &entry.payload_hash, entry.trailing_tlv, entry.key_chain)
            .map_err(|error| refuse(format!("entry {} fails its signature: {error:?}", entry.slug)))?;
        if identity != publisher.id {
            return Err(refuse(format!(
                "entry {} is signed by another key than the server",
                entry.slug
            )));
        }
        apps.push(build_app(&entry));
    }
    Ok(FetchedCatalog {
        apps,
        hidden_apps,
        publisher,
    })
}

fn build_app(entry: &CatalogEntry<'_>) -> CatalogApp {
    CatalogApp::new(
        entry.slug.to_owned(),
        entry.title.unwrap_or(entry.slug).to_owned(),
        entry.description.unwrap_or_default().to_owned(),
        entry.image_size(),
    )
}

#[cfg(test)]
mod tests;
