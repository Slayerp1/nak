#![expect(
    clippy::expect_used,
    clippy::unreachable,
    reason = "a fuzz harness reports a finding by panicking"
)]

use super::*;

pub(crate) fn check_bar_text(text: &str) {
    match parse_bar_text(text) {
        Ok(Some(BarTarget::Open(TypedAddress { address, typed_host }))) => {
            if let Some(typed_host) = typed_host {
                assert_eq!(typed_host, text.trim(), "{text:?}");
                let has_delimiter =
                    typed_host.contains(['/', ':', '?', '#']) || typed_host.contains(char::is_whitespace);
                assert!(!has_delimiter, "{text:?}");
            }
            match address {
                ViewAddress::Page(_) => {}
                ViewAddress::Guest(address @ (GuestAddress::Bundle { .. } | GuestAddress::Document { .. })) => {
                    unreachable!("the bar reads {address:?} from {text:?}")
                }
                ViewAddress::Guest(GuestAddress::File { path, .. } | GuestAddress::Folder { folder: path, .. }) => {
                    let path = path.to_str().expect("the bar reads UTF-8");
                    assert!(!is_shared_or_device_path(path), "{text:?}");
                }
                ViewAddress::Guest(GuestAddress::Remote(remote)) => {
                    let shown = remote.to_string();
                    assert_eq!(RemoteAddress::parse(&shown), Ok(remote), "{text:?}");
                }
            }
        }
        Ok(Some(BarTarget::Search(query))) => assert!(!query.is_empty(), "{text:?}"),
        Ok(None) | Err(_) => {}
    }
}
