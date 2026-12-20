//! Shared `#![no_std]` Markdown parser, HTML tokenizer, link resolver, and `nak-ui` renderer used by `nak-pack`,
//! `guests/viewer`, and `nak-host`.
#![no_std]
#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

extern crate alloc;

#[allow(
    clippy::indexing_slicing,
    reason = "the viewer uses all of it, and its tests cover the slices"
)]
pub mod html;
#[allow(
    clippy::indexing_slicing,
    reason = "the viewer uses all of it, and its tests cover the slices"
)]
pub mod links;
#[allow(clippy::indexing_slicing, reason = "the lines of the source add up to the slice")]
pub mod markdown;
#[allow(
    clippy::indexing_slicing,
    reason = "node ranges and open-stack indices are checked before pushing"
)]
pub mod page;
#[allow(
    clippy::indexing_slicing,
    reason = "node indices and heading levels come from validated Page output"
)]
pub mod show;
#[allow(clippy::indexing_slicing, reason = "node indices are bounded by page.nodes length")]
pub mod toggles;
