//! Preloaded `.nak` app catalog and serialized `LIST_APPS` payload for a served folder or single `.nak` file.
//! Folder scans skip invalid `.nak` files and `.nak` files whose signed asset index is missing or of another build with a
//! notice, and two apps of one `app_id` or a single invalid `.nak` file fail startup.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use sha2::{Digest, Sha256};

use nak_abi::nak_file::{
    MAX_SYM_BYTES, NAK_FILE_SUFFIX, NakHeader, SYM_FILE_SUFFIX, SYM_HASH_BYTES, parse_nak_envelope,
};
use nak_abi::rotation::{PublisherIdentity, holds_local_viewer_key};
use nak_abi::wire::MAX_CATALOG_BYTES;
use nak_pack::asset_index::{VerifiedAssetIndex, read_asset_index_file};
use nak_pack::one_file::{NakFile, OneFileAssets, read_nak_file};
use nak_pack::site::{SiteRoute, find_app_slug, find_site_route, is_windows_device_name};
use nak_transport::{ManifestCheckError, verify_signed_manifest};

use crate::upstream::format_skip_notice;

#[rustfmt::skip]
pub(crate) struct App {
    pub(crate) slug             : String,
    /// The image that `OPEN_APP` sends, without the index and the assets of a one file.
    pub(crate) image            : Bytes,
    pub(crate) sha256           : [u8; 32],
    pub(crate) symbols          : Option<Bytes>,
    pub(crate) prefetches_route : bool,
    pub(crate) files            : AppFiles,
}

impl App {
    /// The bytes of the asset index that a `QUERY` of `/.nakidx` answers, shared with the index the server reads.
    pub(crate) fn asset_index_bytes(&self) -> Option<Bytes> {
        self.files.index()?;
        Some(Bytes::from_owner(IndexBytes(self.files.clone())))
    }
}

/// Each request carries its own handle so one paused across a reload reads from the generation that classified it.
#[derive(Clone)]
pub(crate) enum AppFiles {
    OneFile(Arc<OneFileAssets>),
    Folder(Option<Arc<VerifiedAssetIndex>>),
}

impl AppFiles {
    pub(crate) fn index(&self) -> Option<&VerifiedAssetIndex> {
        match self {
            Self::OneFile(assets) => Some(assets.verified_index()),
            Self::Folder(index) => index.as_deref(),
        }
    }

    /// Whether the asset index of the app lists the path of `route`, its `?query` cut, by binary search.
    pub(crate) fn is_indexed(&self, route: &str) -> bool {
        let path = route.split_once('?').map_or(route, |(path, _)| path);
        self.index().is_some_and(|index| index.index().find(path).is_some())
    }

    pub(crate) fn is_one_file(&self) -> bool {
        matches!(self, Self::OneFile(_))
    }
}

pub(crate) enum Route<'a> {
    App(&'a App),
    Catalog,
    NotFound,
}

#[derive(Default)]
pub(crate) struct Catalog {
    /// Sorted by ascending slug so the root app (`""`) is first.
    apps: Vec<App>,
    body: Bytes,
}

impl Catalog {
    pub(crate) fn load_folder(
        dir: &Path,
        publisher: &PublisherIdentity,
        notices: &mut Vec<String>,
    ) -> Result<Self, String> {
        let entries = fs::read_dir(dir).map_err(|error| format!("cannot read {}: {error}", dir.display()))?;
        let mut files = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|error| format!("cannot read {}: {error}", dir.display()))?
                .path();
            let Some(stem) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(NAK_FILE_SUFFIX))
            else {
                continue;
            };
            if path.is_file() {
                files.push((stem.to_owned(), path.clone()));
            }
        }
        files.sort();
        let mut loaded = Vec::new();
        for (stem, path) in files {
            let slug = match find_app_slug(&stem) {
                Ok(slug) => slug,
                Err(error) => {
                    notices.push(format_skip_notice(&format!("{stem}{NAK_FILE_SUFFIX}"), error));
                    continue;
                }
            };
            match read_app(&path, slug, notices) {
                Ok(app) => loaded.push(app),
                Err(reason) => notices.push(format_skip_notice(&format!("{stem}{NAK_FILE_SUFFIX}"), reason)),
            }
        }
        Self::build(loaded, publisher)
    }

    pub(crate) fn load_file(
        path: &Path,
        publisher: &PublisherIdentity,
        notices: &mut Vec<String>,
    ) -> Result<Self, String> {
        let stem = read_single_file_stem(path)?;
        let app =
            read_app(path, "", notices).map_err(|reason| format!("cannot serve {stem}{NAK_FILE_SUFFIX}: {reason}"))?;
        Self::build(vec![app], publisher)
    }

    pub(crate) fn apps(&self) -> &[App] {
        &self.apps
    }

    pub(crate) fn body(&self) -> &Bytes {
        &self.body
    }

    pub(crate) fn find_app(&self, slug: &[u8]) -> Option<&App> {
        self.apps.iter().find(|app| app.slug.as_bytes() == slug)
    }

    pub(crate) fn classify_path(&self, path: &str) -> Route<'_> {
        let path = path.split_once('?').map_or(path, |(path, _)| path);
        match find_site_route(path, |slug| self.find_app(slug.as_bytes()).is_some()) {
            SiteRoute::App(slug) => self.find_app(slug.as_bytes()).map_or(Route::NotFound, Route::App),
            SiteRoute::Catalog => Route::Catalog,
            SiteRoute::NotFound => Route::NotFound,
        }
    }

    fn build(mut loaded: Vec<LoadedApp>, publisher: &PublisherIdentity) -> Result<Self, String> {
        if let Some(other) = loaded.iter().find(|app| app.identity != *publisher) {
            return Err(if other.identity.genesis == publisher.genesis {
                format!(
                    "{} and the server delegation are signed by different keys of one publisher, \
                     so pack {} again with the key file that signs the delegation",
                    other.file_name, other.file_name
                )
            } else {
                format!(
                    "{} is signed by a different publisher key than the server delegation",
                    other.file_name
                )
            });
        }
        let mut apps_by_id = HashMap::with_capacity(loaded.len());
        for app in &loaded {
            if let Some(first) = apps_by_id.insert(app.header.app_id, app) {
                return Err(if first.payload_hash == app.payload_hash {
                    format!(
                        "{} is a copy of {}, so serve the app under one name",
                        app.file_name, first.file_name
                    )
                } else {
                    format!(
                        "{} and {} carry the same app_id, so give one of them another package or binary name",
                        first.file_name, app.file_name
                    )
                });
            }
        }
        loaded.sort_by(|a, b| a.app.slug.cmp(&b.app.slug));
        let mut body = Vec::new();
        body.extend_from_slice(&(loaded.len() as u32).to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        for app in &loaded {
            #[expect(
                clippy::indexing_slicing,
                reason = "tlv_start is the image length less its trailing TLV"
            )]
            let tlv = &app.app.image[app.tlv_start..];
            body.extend_from_slice(&(app.app.slug.len() as u16).to_le_bytes());
            body.extend_from_slice(&0u16.to_le_bytes());
            body.extend_from_slice(&(tlv.len() as u32).to_le_bytes());
            body.extend_from_slice(bytemuck::bytes_of(&app.header));
            body.extend_from_slice(&app.payload_hash);
            body.extend_from_slice(app.app.slug.as_bytes());
            body.extend_from_slice(tlv);
        }
        if body.len() > MAX_CATALOG_BYTES {
            return Err(format!(
                "app catalog is {} bytes, exceeding the {MAX_CATALOG_BYTES}-byte limit",
                body.len()
            ));
        }
        Ok(Self {
            apps: loaded.into_iter().map(|loaded| loaded.app).collect(),
            body: body.into(),
        })
    }
}

/// Validates the `.nak` file stem used as its sibling asset directory name, rejecting dot-names, `~`, and Win32 devices.
pub(crate) fn read_single_file_stem(path: &Path) -> Result<&str, String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("file name of {} is not valid UTF-8", path.display()))?;
    let stem = name
        .strip_suffix(NAK_FILE_SUFFIX)
        .ok_or_else(|| format!("expected a folder or a {NAK_FILE_SUFFIX} file, got '{name}'"))?;
    if stem.is_empty()
        || stem.starts_with('.')
        || stem.ends_with(['.', ' '])
        || stem.contains([':', '~'])
        || is_windows_device_name(stem)
    {
        return Err(format!(
            "invalid file name '{name}': stem cannot start or end with '.', end with a space, contain ':' or '~', or match a Windows reserved device name"
        ));
    }
    Ok(stem)
}

struct IndexBytes(AppFiles);

impl AsRef<[u8]> for IndexBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.index().map_or(&[], VerifiedAssetIndex::bytes)
    }
}

#[rustfmt::skip]
struct LoadedApp {
    app          : App,
    file_name    : String,
    header       : NakHeader,
    identity     : PublisherIdentity,
    payload_hash : [u8; 32],
    tlv_start    : usize,
}

fn read_app(path: &Path, slug: &str, notices: &mut Vec<String>) -> Result<LoadedApp, String> {
    let NakFile { image, assets } = read_nak_file(path).map_err(|error| error.to_string())?;
    let sha256: [u8; 32] = Sha256::digest(&image).into();
    let envelope = parse_nak_envelope(&image).map_err(|error| error.to_string())?;
    let payload_hash: [u8; 32] = Sha256::digest(envelope.payload).into();
    let identity = verify_signed_manifest(
        &envelope.header,
        &payload_hash,
        envelope.trailing_tlv,
        envelope.key_chain,
    )
    .map_err(|error| match error {
        ManifestCheckError::InvalidKeyChain(error) => format!("its key chain {error}"),
        _ => "invalid Ed25519 signature".to_owned(),
    })?;
    if holds_local_viewer_key(envelope.key_chain, &identity.active) {
        return Err("its key is the public key of the viewer inside nak".to_owned());
    }
    let header = envelope.header;
    let prefetches_route = envelope.prefetches_route;
    let tlv_start = image.len() - envelope.trailing_tlv.len();
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = file_name.strip_suffix(NAK_FILE_SUFFIX).unwrap_or(&file_name);
    let files = match (assets, envelope.asset_index) {
        // The index inside a one file is the one `read_nak_file` checked against the record of the image
        (Some(assets), _) => AppFiles::OneFile(Arc::new(assets)),
        // @SECURITY An image that signs an asset index loads only with that index, since a client of the image fails its
        // View on an index that does not match, and the assets the index lists are checked against it
        (None, Some(record)) => AppFiles::Folder(Some(Arc::new(read_asset_index_file(path, &record)?))),
        (None, None) => AppFiles::Folder(None),
    };
    let sym_path = path.with_file_name(format!("{stem}{SYM_FILE_SUFFIX}"));
    let symbols = match sym_path.is_file() {
        false => None,
        true => match read_symbol_table(&sym_path, envelope.sym_hash) {
            Ok(table) => Some(table.into()),
            Err(reason) => {
                notices.push(format_skip_notice(&format!("{stem}{SYM_FILE_SUFFIX}"), reason));
                None
            }
        },
    };
    Ok(LoadedApp {
        app: App {
            slug: slug.to_owned(),
            image: image.into(),
            sha256,
            symbols,
            prefetches_route,
            files,
        },
        file_name,
        header,
        identity,
        payload_hash,
        tlv_start,
    })
}

fn read_symbol_table(path: &Path, sym_hash: Option<&[u8; SYM_HASH_BYTES]>) -> Result<Vec<u8>, String> {
    let Some(sym_hash) = sym_hash else {
        return Err(format!("its {NAK_FILE_SUFFIX} does not hold a symbol hash"));
    };
    let mut table = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_SYM_BYTES + 1).read_to_end(&mut table))
        .map_err(|error| error.to_string())?;
    if table.len() as u64 > MAX_SYM_BYTES {
        return Err(format!("exceeds the {MAX_SYM_BYTES} B symbol table limit"));
    }
    // @SECURITY A table reaches the clients only when the signed image names its SHA-256, so a stale table or one
    // with renamed functions over unchanged code stays out of the catalog
    if Sha256::digest(&table)[..] != sym_hash[..] {
        return Err("from another build".to_owned());
    }
    Ok(table)
}

#[cfg(test)]
mod tests;
