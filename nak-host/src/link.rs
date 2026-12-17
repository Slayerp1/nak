//! Resolver of the target of a guest link against the address of its View.
//! A target becomes a checked nak address, a local file or folder at a checked route, or a rebuilt address of the web or
//! of mail, and every other target is refused with a line for the Console.
#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

use nak_abi::nak_file::is_forbidden_metadata_char;
use nak_abi::route::{LinkKind, RouteParts, classify_link_target, split_route};

use crate::net::RemoteAddress;
use crate::view::GuestAddress;
use external::parse_external_target;

pub mod address_preview;
pub mod external;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedTarget {
    Nak(GuestAddress),
    External(String),
}

/// `base` is the address and the slug of the guest of the link, which a route of the app and a path of its server need.
/// A page of the Host does not have one, so its links name whole addresses.
pub fn resolve_target(base: Option<(&GuestAddress, &str)>, target: &str) -> Result<ResolvedTarget, String> {
    let refused = |reason: &str| format!("the link target \"{}\" {reason}", escape_target(target));
    match (classify_link_target(target), base) {
        (LinkKind::Route(_) | LinkKind::App(_), None) => Err(refused(
            "names a place inside an app, and this page does not hold an app",
        )),
        (LinkKind::Route(parts), Some(base)) => resolve_route(base, parts)
            .map(ResolvedTarget::Nak)
            .ok_or_else(|| refused("is not a valid route")),
        (LinkKind::App(_), Some((GuestAddress::File { .. } | GuestAddress::Document { .. }, _))) => {
            Err(refused("names a path of a server, and a local file does not have one"))
        }
        (LinkKind::App(_), Some((GuestAddress::Bundle { .. }, _))) => {
            Err(refused("names a path of a server, and a bundled app does not have one"))
        }
        (LinkKind::App(parts), Some((folder @ GuestAddress::Folder { .. }, _))) => folder
            .with_folder_route("", &parts.to_string())
            .map(ResolvedTarget::Nak)
            .ok_or_else(|| refused("is not a valid route")),
        (LinkKind::App(parts), Some((GuestAddress::Remote(remote), _))) => {
            let address = remote
                .with_guest_route("", &parts.to_string())
                .map_err(|_| refused("is not a valid route"))?;
            Ok(ResolvedTarget::Nak(GuestAddress::Remote(address)))
        }
        (LinkKind::Remote(text), _) => {
            let address = RemoteAddress::parse(text).map_err(|error| refused(&escape_target(&error)))?;
            Ok(ResolvedTarget::Nak(GuestAddress::Remote(address)))
        }
        (LinkKind::Other, _) => parse_external_target(target)
            .map(ResolvedTarget::External)
            .map_err(|reason| refused(&escape_target(&reason))),
    }
}

/// Resolves relative route `parts` against `base` (`(address, slug)`), returning `None` if the joined route is invalid.
pub fn resolve_route((address, slug): (&GuestAddress, &str), parts: RouteParts<'_>) -> Option<GuestAddress> {
    let join_valid = |route: &str| {
        let joined = join_route(route, parts);
        split_route(&joined).validate().ok()?;
        Some(joined)
    };
    match address {
        GuestAddress::Remote(remote) => {
            let route = remote.format_guest_route(slug).unwrap_or_default();
            let joined = join_route(&route, parts);
            remote.with_guest_route(slug, &joined).ok().map(GuestAddress::Remote)
        }
        GuestAddress::File { path, route } => Some(GuestAddress::File {
            path: path.clone(),
            route: join_valid(route)?,
        }),
        GuestAddress::Document { folder, route } => Some(GuestAddress::Document {
            folder: folder.clone(),
            route: join_valid(route)?,
        }),
        GuestAddress::Folder { .. } => {
            let joined = join_route(&address.format_guest_route(slug), parts);
            address.with_folder_route(slug, &joined)
        }
        GuestAddress::Bundle { route } => Some(GuestAddress::Bundle {
            route: join_valid(route)?,
        }),
    }
}

/// `target` with each control character and each character `is_forbidden_metadata_char` refuses as U+FFFD, so a line
/// of the Console shows the text in the order it is stored.
pub fn escape_target(target: &str) -> String {
    target
        .chars()
        .map(|ch| {
            if ch.is_control() || is_forbidden_metadata_char(ch) {
                char::REPLACEMENT_CHARACTER
            } else {
                ch
            }
        })
        .collect()
}

fn join_route(current: &str, target: RouteParts<'_>) -> String {
    let base = split_route(current);
    let joined = if !target.path.is_empty() {
        target
    } else if target.query.is_some() {
        RouteParts {
            path: base.path,
            ..target
        }
    } else {
        RouteParts {
            path: base.path,
            query: base.query,
            fragment: target.fragment,
        }
    };
    joined.to_string()
}

#[cfg(test)]
mod tests;
