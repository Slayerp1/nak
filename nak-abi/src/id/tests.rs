use super::*;
use crate::element::DISABLED_ID;

const LIST: &[u8] = b"col_0";
const OTHER_LIST: &[u8] = b"col_1";

// Catches a change of the hash or of the tag, which would move every id a guest of the ABI already wrote and every
// `#name` that finds one
#[test]
fn ids_keep_the_values_guests_were_built_with() {
    #[rustfmt::skip]
    let rows: [(&[u8], u64, u64); 6] = [
        (b"",         0x4bf2_9ce4_8422_2325, 0xcfd0_bfc1_0000_002a),
        (b"bar",      0x0039_3419_1339_461a, 0x9300_7203_0000_002a),
        (b"gallery",  0x1cdc_464b_0133_375d, 0x9def_7116_0000_002a),
        (b"comment",  0x0a00_21ca_40ae_ac3e, 0xcaae_8df4_0000_002a),
        (b"row",      0x0a0b_c119_6111_ad9b, 0xeb1a_6c82_0000_002a),
        (b"\xc3\xa9", 0x0ac2_1707_b718_1e01, 0xbdda_0906_0000_002a),
    ];
    for (name, plain, item) in rows {
        assert_eq!((id(name), item_id(name, 42)), (plain, item));
    }
}

// Catches an item_index that reads an index out of an item of another list, a plain id, 0 or DISABLED_ID
#[test]
fn item_index_reads_back_only_the_index_of_an_item_of_its_list() {
    for index in [0, 1, u32::MAX] {
        assert_eq!(item_index(item_id(LIST, index), LIST), Some(index));
        assert_eq!(item_index(item_id(OTHER_LIST, index), LIST), None);
    }
    let others = [0, DISABLED_ID, id(LIST), child_id(item_id(LIST, 0), 1)];
    for other in others {
        assert_eq!(item_index(other, LIST), None);
    }
}

// Catches an id or a child_id that keeps bit 63 of its hash, which lets a plain id be equal to an item_id
#[test]
fn plain_ids_keep_bit_63_clear_and_stay_nonzero() {
    let parent = id(LIST);
    for part in 0..16 {
        for plain in [parent, child_id(parent, part)] {
            assert!(plain & !ID_PLAIN_MASK == 0 && plain != 0);
        }
    }
}
