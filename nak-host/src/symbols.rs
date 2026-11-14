//! Untrusted `.sym` symbol table reader and guest fault `pc` resolver.
//! Accepts a local or fetched table only when it fits within the ABI size bound and its header tag matches the loaded image signature, requires printable ASCII symbol names, and resolves the innermost function covering the faulting `pc`.
#![forbid(unsafe_code)]

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::str;
use std::sync::mpsc::Sender;

use crate::fetch::{
    LoadPayload, LoadResult, RemoteAddress, WakeProxy, fetch_symbol_table, spawn_load,
};
use nak_abi::{MAX_SYM_BYTES, SYM_FILE_SUFFIX, SYM_NAME_BYTES, strip_sym_tag};

const MAX_SHOWN_NAME_BYTES: usize = 256;
const CUT_NAME_MARK: &str = "...";

#[derive(Copy, Clone)]
pub struct FaultLookup {
    pub signature: [u8; 64],
    pub pc: u32,
}

pub fn read_fault_symbol(nak_path: &Path, lookup: &FaultLookup) -> Option<String> {
    let mut table = Vec::new();
    File::open(nak_path.with_extension(SYM_FILE_SUFFIX.trim_start_matches('.')))
        .and_then(|file| file.take(MAX_SYM_BYTES + 1).read_to_end(&mut table))
        .ok()?;
    find_fault_symbol(&table, lookup)
}

pub fn spawn_symbol_fetch(
    remote: RemoteAddress,
    lookup: FaultLookup,
    ticket: u64,
    load_sender: Sender<LoadResult>,
    wake: WakeProxy,
) {
    spawn_load(ticket, load_sender, wake, move || {
        let table = fetch_symbol_table(&remote);
        LoadPayload::Symbol(table.and_then(|table| find_fault_symbol(&table, &lookup)))
    });
}

// @SECURITY The table is unsigned and may come from any server, so it reaches the banner only when its tag names the loaded image and it stays within MAX_SYM_BYTES, and the name it gives is printable ASCII with no space, cut at MAX_SHOWN_NAME_BYTES
pub fn find_fault_symbol(table: &[u8], lookup: &FaultLookup) -> Option<String> {
    if table.len() as u64 > MAX_SYM_BYTES {
        return None;
    }
    let body = strip_sym_tag(table, &lookup.signature)?;
    let mut innermost: Option<SymbolLine<'_>> = None;
    for line in str::from_utf8(body).ok()?.lines() {
        let Some(symbol) = parse_symbol_line(line) else {
            continue;
        };
        let contains_pc = lookup
            .pc
            .checked_sub(symbol.addr)
            .is_some_and(|offset| offset < symbol.size);
        if contains_pc && innermost.is_none_or(|kept| symbol.is_inside(&kept)) {
            innermost = Some(symbol);
        }
    }
    innermost.map(|symbol| symbol.format_location(lookup.pc))
}

#[derive(Copy, Clone)]
struct SymbolLine<'a> {
    addr: u32,
    size: u32,
    name: &'a str,
}

impl SymbolLine<'_> {
    fn is_inside(&self, other: &Self) -> bool {
        self.size < other.size || (self.size == other.size && self.addr > other.addr)
    }

    fn format_location(&self, pc: u32) -> String {
        let offset = pc - self.addr;
        if self.name.len() > MAX_SHOWN_NAME_BYTES {
            let shown = &self.name[..MAX_SHOWN_NAME_BYTES];
            format!("{shown}{CUT_NAME_MARK}+0x{offset:x}")
        } else {
            format!("{}+0x{offset:x}", self.name)
        }
    }
}

fn parse_symbol_line(line: &str) -> Option<SymbolLine<'_>> {
    let mut fields = line.splitn(3, ' ');
    let addr = u32::from_str_radix(fields.next()?, 16).ok()?;
    let size = fields.next()?.parse().ok().filter(|&size: &u32| size > 0)?;
    let name = fields.next().filter(|name| {
        !name.is_empty() && name.bytes().all(|byte| SYM_NAME_BYTES.contains(&byte))
    })?;
    Some(SymbolLine { addr, size, name })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nak_abi::{SYM_TAG_BYTES, SYM_TAG_PREFIX};

    const SIGNATURE: [u8; 64] = [0xA5; 64];
    const PC: u32 = 0x1010;

    // Catches a table that reaches the banner with a control character, a space or the tag of another build, a tag line ended by CRLF that is turned away, an outer function shown where an inner one holds the pc, and a long name shown whole.
    #[test]
    fn only_a_bounded_printable_table_of_this_build_names_the_innermost_function() {
        let lookup = FaultLookup {
            signature: SIGNATURE,
            pc: PC,
        };
        let build = |tag: &[u8], lines: &[&str]| {
            let mut table = String::from(SYM_TAG_PREFIX);
            for byte in &tag[..SYM_TAG_BYTES] {
                table.push_str(&format!("{byte:02x}"));
            }
            table.push('\n');
            for line in lines {
                table.push_str(line);
                table.push('\n');
            }
            table.into_bytes()
        };
        let find = |table: Vec<u8>| find_fault_symbol(&table, &lookup);

        let nested = ["00001000 64 outer", "00001008 16 inner", "00001010 0 empty"];
        assert_eq!(
            find(build(&SIGNATURE, &nested)).as_deref(),
            Some("inner+0x8")
        );
        assert_eq!(find(build(&[0; 64], &nested)), None);
        let crlf = String::from_utf8(build(&SIGNATURE, &nested))
            .unwrap()
            .replace('\n', "\r\n");
        assert_eq!(find(crlf.into_bytes()).as_deref(), Some("inner+0x8"));
        assert_eq!(
            find(build(&SIGNATURE, &["00001000 64 out\u{1b}[31mer"])),
            None
        );
        assert_eq!(
            find(build(&SIGNATURE, &["00001000 64 out\u{202e}er"])),
            None
        );
        assert_eq!(find(build(&SIGNATURE, &["00002000 16 elsewhere"])), None);

        assert_eq!(find(build(&SIGNATURE, &["00001000 64 out er"])), None);

        let long_name = "n".repeat(MAX_SHOWN_NAME_BYTES + 1);
        let long_line = format!("00001000 64 {long_name}");
        let shown = find(build(&SIGNATURE, &[&long_line])).unwrap();
        assert_eq!(
            shown,
            format!("{}{CUT_NAME_MARK}+0x10", &long_name[..MAX_SHOWN_NAME_BYTES])
        );
    }
}
