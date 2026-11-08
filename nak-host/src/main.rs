pub mod atlas;
pub mod layout;
pub mod sandbox;

#[cfg(test)]
mod measure;
#[cfg(test)]
mod pipeline;

use nak_abi::{FrameContext, GpuPrimitive, NakHeader, UiElement};

fn main() {
    println!(
        "nak v{} (NakHeader: {}B, FrameContext: {}B, UiElement: {}B, GpuPrimitive: {}B)",
        env!("CARGO_PKG_VERSION"),
        core::mem::size_of::<NakHeader>(),
        core::mem::size_of::<FrameContext>(),
        core::mem::size_of::<UiElement>(),
        core::mem::size_of::<GpuPrimitive>(),
    );
}
