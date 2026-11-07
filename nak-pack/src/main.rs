use nak_abi::NAK_MAGIC;

fn main() {
    println!(
        "nak-pack v{} (magic: 0x{:02X}_{}{}{})",
        env!("CARGO_PKG_VERSION"),
        NAK_MAGIC[0],
        NAK_MAGIC[1] as char,
        NAK_MAGIC[2] as char,
        NAK_MAGIC[3] as char,
    );
}
