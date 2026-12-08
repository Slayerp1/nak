//! Untrusted `.sym` symbol table reader for the banner of a guest fault.
//! Accepts a local or fetched table only when it fits the ABI size bound and its SHA-256 equals the hash the signed
//! image holds, and cuts the name of each function that `nak_abi::nak_file::find_symbols` finds.
#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use nak_abi::nak_file::{FoundSymbol, MAX_SYM_BYTES, SYM_FILE_SUFFIX, SYM_HASH_BYTES, find_symbols};

const MAX_SHOWN_NAME_BYTES: usize = 256;
const CUT_NAME_MARK: &str = "...";
const RUNTIME_NAMES: [&str; 6] = ["rust_begin_unwind", "memcpy", "memmove", "memset", "memcmp", "bcmp"];
const RUNTIME_PREFIXES: [&str; 4] = ["core::", "alloc::", "compiler_builtins::", "__rustc::"];
const PRIMITIVE_TYPES: [&str; 19] = [
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize",
    "f16", "f32", "f64", "f128",
];

pub struct FaultLookup {
    pub sym_hash: Option<[u8; SYM_HASH_BYTES]>,
    pub pcs: Vec<u32>,
}

pub struct FrameSymbol {
    name: String,
    offset: u32,
}

impl FrameSymbol {
    pub fn offset(&self) -> u32 {
        self.offset
    }

    pub fn is_runtime(&self) -> bool {
        let name = self.name.strip_prefix('<');
        let unwrapped = name.unwrap_or(&self.name);
        RUNTIME_NAMES.contains(&unwrapped)
            || RUNTIME_PREFIXES.iter().any(|prefix| unwrapped.starts_with(prefix))
            || name.is_some_and(is_primitive_impl)
    }
}

impl From<FoundSymbol<'_>> for FrameSymbol {
    fn from(found: FoundSymbol<'_>) -> Self {
        let name = match found.name.get(..MAX_SHOWN_NAME_BYTES) {
            Some(shown) if shown.len() < found.name.len() => format!("{shown}{CUT_NAME_MARK}"),
            _ => found.name.to_owned(),
        };
        Self {
            name,
            offset: found.offset,
        }
    }
}

impl fmt::Display for FrameSymbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}+0x{:x}", self.name, self.offset)
    }
}

pub fn read_fault_symbols(nak_path: &Path, lookup: &FaultLookup) -> Vec<Option<FrameSymbol>> {
    let mut table = Vec::new();
    let is_read = lookup.sym_hash.is_some()
        && File::open(nak_path.with_extension(SYM_FILE_SUFFIX.trim_start_matches('.')))
            .and_then(|file| file.take(MAX_SYM_BYTES + 1).read_to_end(&mut table))
            .is_ok();
    if !is_read {
        return Vec::new();
    }
    find_fault_symbols(&table, lookup)
}

// @SECURITY The table may come from any server, so it reaches the banner only when it stays within MAX_SYM_BYTES and
// its SHA-256 equals the hash of the signed image, and each name it gives is cut at MAX_SHOWN_NAME_BYTES
pub fn find_fault_symbols(table: &[u8], lookup: &FaultLookup) -> Vec<Option<FrameSymbol>> {
    let is_of_build = table.len() as u64 <= MAX_SYM_BYTES
        && (lookup.sym_hash).is_some_and(|sym_hash| Sha256::digest(table)[..] == sym_hash[..]);
    if !is_of_build {
        return Vec::new();
    }
    let mut found = vec![None; lookup.pcs.len()];
    find_symbols(table, &lookup.pcs, &mut found);
    found.into_iter().map(|found| found.map(FrameSymbol::from)).collect()
}

fn is_primitive_impl(name: &str) -> bool {
    let Some((impl_head, _)) = name.split_once(">::") else {
        return false;
    };
    let (self_type, trait_path) = match impl_head.split_once(" as ") {
        Some((self_type, trait_path)) => (self_type, Some(trait_path)),
        None => (impl_head, None),
    };
    let is_primitive = self_type.starts_with(['[', '*']) || PRIMITIVE_TYPES.contains(&self_type);
    is_primitive && trait_path.is_none_or(|path| RUNTIME_PREFIXES.iter().any(|prefix| path.starts_with(prefix)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PC: u32 = 0x1010;

    #[test]
    fn only_a_table_of_this_build_names_the_function_and_a_long_name_is_cut() {
        let lookup_of = |table: &str| FaultLookup {
            sym_hash: Some(Sha256::digest(table).into()),
            pcs: vec![PC],
        };
        let format_names = |table: &str, lookup: &FaultLookup| {
            let symbols = find_fault_symbols(table.as_bytes(), lookup);
            symbols
                .iter()
                .map(|symbol| symbol.as_ref().map(FrameSymbol::to_string))
                .collect::<Vec<_>>()
        };
        let table = "00001000 64 outer\n00001008 16 inner\n";
        assert_eq!(format_names(table, &lookup_of(table)), [Some("inner+0x8".to_owned())]);
        let renamed = table.replace("inner", "other");
        assert!(format_names(&renamed, &lookup_of(table)).is_empty());

        let long_name = "n".repeat(MAX_SHOWN_NAME_BYTES + 1);
        let long_table = format!("00001000 64 {long_name}\n");
        assert_eq!(
            format_names(&long_table, &lookup_of(&long_table)),
            [Some(format!(
                "{}{CUT_NAME_MARK}+0x10",
                &long_name[..MAX_SHOWN_NAME_BYTES]
            ))]
        );
    }

    // Catches a banner that names a function of the Rust runtime as the caller of a fault, or that looks past a
    // function of the app that a demangled name puts behind a `<`.
    #[test]
    fn the_runtime_is_core_alloc_the_builtins_and_their_methods_on_primitives() {
        let is_runtime = |name: &str| {
            FrameSymbol {
                name: name.to_owned(),
                offset: 0,
            }
            .is_runtime()
        };
        let runtime = [
            "__rustc::rust_begin_unwind",
            "rust_begin_unwind",
            "memcpy",
            "compiler_builtins::mem::memcpy",
            "core::panicking::panic",
            "alloc::raw_vec::handle_error",
            "<core::fmt::Formatter>::pad_integral",
            "<alloc::vec::Vec<u8>>::push",
            "<[u8]>::copy_from_slice",
            "<u32>::checked_add",
            "<str>::find",
            "<*const u8>::add",
            "<u32 as core::fmt::Display>::fmt",
        ];
        for name in runtime {
            assert!(is_runtime(name), "{name}");
        }
        let app = [
            "crash::unwrap_missing_value",
            "nak_render",
            "<crash::Foo as core::fmt::Display>::fmt",
            "<nak_sdk::ArenaWriter as core::fmt::Write>::write_str",
            "<studio::TextSlot<80>>::set",
            "<u32 as crash::Widget>::draw",
            "<[u8] as crash::Widget>::draw",
        ];
        for name in app {
            assert!(!is_runtime(name), "{name}");
        }
    }
}
