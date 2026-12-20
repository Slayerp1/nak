use alloc::vec;

use nak_abi::id::id;
use nak_abi::route::decode_percent;

use crate::page::{Kind, Node, Page};

const MAX_TOGGLED: usize = 64;

/// Keys of `<details>` blocks toggled away from their default `open` state. Lives outside the page arena so state
/// survives file reloads and cross-page navigation.
pub struct Toggles {
    keys: [u64; MAX_TOGGLED],
}

impl Toggles {
    pub const fn new() -> Self {
        Self { keys: [0; MAX_TOGGLED] }
    }

    pub fn is_open(&self, details: Node) -> bool {
        (details.number != 0) != self.keys.contains(&details.id())
    }

    pub fn toggle_clicked(&mut self, page: &Page, clicked_id: u64) {
        let is_clicked = |node: &Node| node.kind == Kind::Details && node.id() == clicked_id;
        if clicked_id != 0 && page.nodes.iter().any(is_clicked) {
            self.toggle(clicked_id);
        }
    }

    pub fn open_details_for(&mut self, page: &Page, fragment: &str) {
        let mut decoded = vec![0; fragment.len()];
        let part_id = id(decode_percent(fragment, &mut decoded).unwrap_or_default());
        // An anchor outside a heading is not drawn, so the Host would not find it.
        let is_part = |(at, node): (usize, &Node)| {
            node.kind == Kind::Heading
                && (node.id() == part_id
                    || page.nodes[at + 1..node.next as usize]
                        .iter()
                        .any(|inside| inside.kind == Kind::Anchor && inside.id() == part_id))
        };
        let Some(part) = page.nodes.iter().enumerate().position(is_part) else {
            return;
        };
        for details in &page.nodes[..part] {
            if details.kind == Kind::Details && details.next as usize > part && !self.is_open(*details) {
                self.toggle(details.id());
            }
        }
    }

    // The newest key comes first, so the oldest one goes when the array is full.
    fn toggle(&mut self, key: u64) {
        if let Some(known) = self.keys.iter_mut().find(|known| **known == key) {
            *known = 0;
            return;
        }
        self.keys.copy_within(..MAX_TOGGLED - 1, 1);
        self.keys[0] = key;
    }
}

impl Default for Toggles {
    fn default() -> Self {
        Self::new()
    }
}
