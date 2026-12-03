//! Resolver of the target of a guest link against the address of its View.
//! A target becomes a checked nak address, a local file at a checked route, or a rebuilt address of the web or of mail,
//! and every other target is refused with a line for the Console.
#![forbid(unsafe_code)]

use nak_abi::nak_file::is_forbidden_metadata_char;
use nak_abi::route::{LinkKind, RouteParts, parse_link_target, split_route};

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

pub fn resolve_target(
    current: &GuestAddress,
    slug: Option<&str>,
    target: &str,
) -> Result<ResolvedTarget, String> {
    let refused = |reason: &str| format!("the link target \"{}\" {reason}", escape_target(target));
    match parse_link_target(target) {
        LinkKind::Route(parts) => match current {
            GuestAddress::Remote(remote) => {
                let Some(slug) = slug else {
                    return Err(refused("needs the app to answer first"));
                };
                let route = remote.format_guest_route(slug).unwrap_or_default();
                let address = remote
                    .with_guest_route(slug, &join_route(&route, parts))
                    .map_err(|_| refused("is not a valid route"))?;
                Ok(ResolvedTarget::Nak(GuestAddress::Remote(address)))
            }
            GuestAddress::File { path, route } => {
                let joined = join_route(route, parts);
                split_route(&joined)
                    .check()
                    .map_err(|_| refused("is not a valid route"))?;
                Ok(ResolvedTarget::Nak(GuestAddress::File {
                    path: path.clone(),
                    route: joined,
                }))
            }
        },
        LinkKind::App(parts) => {
            let GuestAddress::Remote(remote) = current else {
                return Err(refused(
                    "names a path of a server, and a local file does not have one",
                ));
            };
            let address = remote
                .with_guest_route("", &parts.to_string())
                .map_err(|_| refused("is not a valid route"))?;
            Ok(ResolvedTarget::Nak(GuestAddress::Remote(address)))
        }
        LinkKind::Remote(text) => {
            let address =
                RemoteAddress::parse(text).map_err(|error| refused(&escape_target(&error)))?;
            Ok(ResolvedTarget::Nak(GuestAddress::Remote(address)))
        }
        LinkKind::Other => parse_external_target(target)
            .map(ResolvedTarget::External)
            .map_err(|reason| refused(&escape_target(&reason))),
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
