//! Preloaded `.nak` app catalog and serialized `LIST_APPS` payload for a served folder or single `.nak` file.
//! Folder scans skip invalid `.nak` files with a notice, and two apps of one `app_id` or a single invalid `.nak` file
//! fail startup.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use bytes::Bytes;
use sha2::{Digest, Sha256};

use nak_abi::nak_file::{
    MAX_IMAGE_BYTES, MAX_SYM_BYTES, NAK_FILE_SUFFIX, NakHeader, SYM_FILE_SUFFIX, SYM_HASH_BYTES, parse_nak_envelope,
};
use nak_abi::rotation::PublisherIdentity;
use nak_abi::wire::{MAX_CATALOG_BYTES, is_valid_slug};
use nak_transport::{ManifestCheckError, verify_signed_manifest};

pub(crate) const ROOT_STEM: &str = "index";
const DEVICE_NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
const NUMBERED_DEVICE_PREFIXES: [&str; 2] = ["COM", "LPT"];
const DEVICE_NUMBERS: [&str; 12] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"];

#[rustfmt::skip]
pub(crate) struct App {
    pub(crate) slug             : String,
    pub(crate) image            : Bytes,
    pub(crate) sha256           : [u8; 32],
    pub(crate) symbols          : Option<Bytes>,
    pub(crate) prefetches_route : bool,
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
            let slug = if stem == ROOT_STEM { "" } else { stem.as_str() };
            if stem != ROOT_STEM && (slug.is_empty() || !is_valid_slug(slug.as_bytes())) {
                notices.push(format!(
                    "Skipped {stem}{NAK_FILE_SUFFIX} (invalid slug, expected 1..=64 ASCII lowercase letters, digits, '-', or '_')"
                ));
                continue;
            }
            if stem != ROOT_STEM && is_windows_device_name(slug) {
                notices.push(format!(
                    "Skipped {stem}{NAK_FILE_SUFFIX} (Windows reserved device name)"
                ));
                continue;
            }
            match read_app(&path, slug, notices) {
                Ok(app) => loaded.push(app),
                Err(reason) => notices.push(format!("Skipped {stem}{NAK_FILE_SUFFIX} ({reason})")),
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
        let segment = path
            .strip_prefix('/')
            .and_then(|rest| rest.split('/').next())
            .unwrap_or_default();
        if !segment.is_empty()
            && let Some(app) = self.find_app(segment.as_bytes())
        {
            return Route::App(app);
        }
        match self.find_app(b"") {
            Some(root) => Route::App(root),
            None if path == "/" => Route::Catalog,
            None => Route::NotFound,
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

/// Matches Windows reserved device names on the prefix before the first `.` after trimming trailing spaces and dots
/// (matching Go `filepath.IsLocal` and CPython `ntpath.isreserved`).
pub(crate) fn is_windows_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end_matches([' ', '.']);
    if DEVICE_NAMES.iter().any(|device| stem.eq_ignore_ascii_case(device)) {
        return true;
    }
    let (Some(prefix), Some(number)) = (stem.get(..3), stem.get(3..)) else {
        return false;
    };
    NUMBERED_DEVICE_PREFIXES
        .iter()
        .any(|device| prefix.eq_ignore_ascii_case(device))
        && DEVICE_NUMBERS.contains(&number)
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
    let size = fs::metadata(path).map_err(|error| error.to_string())?.len();
    if size > MAX_IMAGE_BYTES {
        return Err(format!(
            "file is {size} B, exceeding the {MAX_IMAGE_BYTES} B image limit"
        ));
    }
    let image = fs::read(path).map_err(|error| error.to_string())?;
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
    let header = envelope.header;
    let prefetches_route = envelope.prefetches_route;
    let tlv_start = image.len() - envelope.trailing_tlv.len();
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = file_name.strip_suffix(NAK_FILE_SUFFIX).unwrap_or(&file_name);
    let sym_path = path.with_file_name(format!("{stem}{SYM_FILE_SUFFIX}"));
    let symbols = match sym_path.is_file() {
        false => None,
        true => match read_symbol_table(&sym_path, envelope.sym_hash) {
            Ok(table) => Some(table.into()),
            Err(reason) => {
                notices.push(format!("Skipped {stem}{SYM_FILE_SUFFIX} ({reason})"));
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
