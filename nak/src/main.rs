use nak_abi::{GpuPrimitive, NakHeader, UiElement};

fn main() {
    println!(
        "nak v{} (NakHeader: {}B, UiElement: {}B, GpuPrimitive: {}B)",
        env!("CARGO_PKG_VERSION"),
        core::mem::size_of::<NakHeader>(),
        core::mem::size_of::<UiElement>(),
        core::mem::size_of::<GpuPrimitive>(),
    );
}
