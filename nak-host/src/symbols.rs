//! Untrusted `.sym` symbol table reader for the banner of a guest fault.
//! Accepts a local or fetched table only when it fits the ABI size bound and its SHA-256 equals the hash the signed
//! image holds, and cuts the name of the function that `nak_abi::nak_file::find_symbol` finds.
#![forbid(unsafe_code)]

use std::fs::File;
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use nak_abi::nak_file::{MAX_SYM_BYTES, SYM_FILE_SUFFIX, SYM_HASH_BYTES, find_symbol};

const MAX_SHOWN_NAME_BYTES: usize = 256;
const CUT_NAME_MARK: &str = "...";

#[derive(Copy, Clone)]
pub struct FaultLookup {
    pub sym_hash: [u8; SYM_HASH_BYTES],
    pub pc: u32,
}

pub fn read_fault_symbol(nak_path: &Path, lookup: &FaultLookup) -> Option<String> {
    let mut table = Vec::new();
    File::open(nak_path.with_extension(SYM_FILE_SUFFIX.trim_start_matches('.')))
        .and_then(|file| file.take(MAX_SYM_BYTES + 1).read_to_end(&mut table))
        .ok()?;
    find_fault_symbol(&table, lookup)
}

// @SECURITY The table may come from any server, so it reaches the banner only when it stays within MAX_SYM_BYTES and
// its SHA-256 equals the hash of the signed image, and the name it gives is cut at MAX_SHOWN_NAME_BYTES
pub fn find_fault_symbol(table: &[u8], lookup: &FaultLookup) -> Option<String> {
    if table.len() as u64 > MAX_SYM_BYTES || Sha256::digest(table)[..] != lookup.sym_hash[..] {
        return None;
    }
    let found = find_symbol(table, lookup.pc)?;
    let offset = found.offset;
    Some(match found.name.get(..MAX_SHOWN_NAME_BYTES) {
        Some(shown) if shown.len() < found.name.len() => {
            format!("{shown}{CUT_NAME_MARK}+0x{offset:x}")
        }
        _ => format!("{}+0x{offset:x}", found.name),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PC: u32 = 0x1010;

    #[test]
    fn only_a_table_of_this_build_names_the_function_and_a_long_name_is_cut() {
        let lookup_of = |table: &str| FaultLookup {
            sym_hash: Sha256::digest(table).into(),
            pc: PC,
        };
        let table = "00001000 64 outer\n00001008 16 inner\n";
        assert_eq!(
            find_fault_symbol(table.as_bytes(), &lookup_of(table)).as_deref(),
            Some("inner+0x8")
        );
        let renamed = table.replace("inner", "other");
        assert_eq!(find_fault_symbol(renamed.as_bytes(), &lookup_of(table)), None);

        let long_name = "n".repeat(MAX_SHOWN_NAME_BYTES + 1);
        let long_table = format!("00001000 64 {long_name}\n");
        assert_eq!(
            find_fault_symbol(long_table.as_bytes(), &lookup_of(&long_table)),
            Some(format!("{}{CUT_NAME_MARK}+0x10", &long_name[..MAX_SHOWN_NAME_BYTES]))
        );
    }
}
