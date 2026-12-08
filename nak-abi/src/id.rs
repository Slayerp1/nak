//! The ids of elements, FNV-1a 64 of a name in bytes. A guest names its elements with them through `nak-ui`, and the Host
//! finds the element of a `#name` fragment with the same functions, so the values are part of the ABI.

/// The bits an `id` or a `child_id` can hold. Bit 63 is 1 in every `item_id` and 0 in every other id, so the two kinds do
/// not meet.
pub const ID_PLAIN_MASK: u64 = 0x7FFF_FFFF_FFFF_FFFF;
const FNV64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV64_PRIME: u64 = 0x0000_0100_0000_01b3;
const ITEM_TAG_BIT: u32 = 1 << 31;

/// FNV-1a 64 of `name` within `ID_PLAIN_MASK`, with 0 mapped to 1 because 0 leaves an element without a name.
pub const fn id(name: &[u8]) -> u64 {
    replace_zero(hash_fnv1a_64(FNV64_OFFSET_BASIS, name) & ID_PLAIN_MASK)
}

/// The id of item `index` of the list `name`, with the tag of `name` in the upper 32 bits and `index` in the lower 32
/// bits. The tag is the XOR of the two halves of FNV-1a 64 of `name` with bit 31 set, and `0xFFFF_FFFF` becomes
/// `0xFFFF_FFFE` so that an item does not equal `DISABLED_ID`. Two names with the same tag share their ids, about one
/// pair in two billion.
#[inline]
pub const fn item_id(name: &[u8], index: u32) -> u64 {
    ((calculate_item_tag(name) as u64) << 32) | index as u64
}

/// The `index` of `item_id(name, index)` when `id` is that id, and `None` for any other id, 0 and `DISABLED_ID`
/// included.
#[inline]
pub const fn item_index(id: u64, name: &[u8]) -> Option<u32> {
    if (id >> 32) as u32 == calculate_item_tag(name) {
        Some(id as u32)
    } else {
        None
    }
}

/// The id of the part `part_id` inside the element `parent_id`, for a component that gives each of its parts an id, within
/// `ID_PLAIN_MASK` and with 0 mapped to 1 like `id`.
pub const fn child_id(parent_id: u64, part_id: u64) -> u64 {
    replace_zero(hash_fnv1a_64(parent_id, &part_id.to_le_bytes()) & ID_PLAIN_MASK)
}

const fn hash_fnv1a_64(mut hash: u64, mut bytes: &[u8]) -> u64 {
    while let [byte, tail @ ..] = bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(FNV64_PRIME);
        bytes = tail;
    }
    hash
}

const fn calculate_item_tag(name: &[u8]) -> u32 {
    let hash = hash_fnv1a_64(FNV64_OFFSET_BASIS, name);
    let tag = ((hash >> 32) as u32 ^ hash as u32) & !ITEM_TAG_BIT;
    let tag = if tag == !ITEM_TAG_BIT { tag - 1 } else { tag };
    tag | ITEM_TAG_BIT
}

const fn replace_zero(hash: u64) -> u64 {
    if hash == 0 { 1 } else { hash }
}

#[cfg(test)]
mod tests;
