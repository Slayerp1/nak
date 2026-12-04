//! Per-frame guest request buffer and the `FrameContext` submission hook.
//! Guests that do not submit requests drop both the static buffers and the hook at link time.

use core::mem;
use core::ptr;

use nak_abi::frame::FrameContext;
use nak_abi::queue::{MAX_SQES, OP_NAVIGATE_ROUTE, OP_SCROLL_INTO_VIEW, SQE_REPLACE_ROUTE, Sqe};
use nak_abi::wire::MAX_ROUTE_LEN;

// @PERF Plain `static mut` written only by `submit`, so LLVM folds `NET_HOOKS` to `None` in guests that do not submit
// requests. An atomic load would survive dead-code elimination in `run_frame`
pub(crate) static mut NET_HOOKS: Option<NetHooks> = None;
// @SAFETY Any bytes make a valid `Sqe`, zeros included. A guest runs on one thread, and every access goes through a raw
// pointer without a reference to the static
static mut SQE_BUF: [Sqe; MAX_SQES as usize] = unsafe { mem::zeroed() };
static mut SQE_LEN: u32 = 0;
static mut ROUTE_BUF: [u8; MAX_ROUTE_LEN] = [0; MAX_ROUTE_LEN];

/// Navigates the View to `route` (an in-app `/path`, `?query`, or `#fragment` such as `"/gallery"`, `"?tab=2"`, or
/// `"#top"`), resolved relative to the current route like `Ui::link_to`. Pushes a new history entry when user input (a
/// click, key press, or field submit) reached the guest since its last push, and replaces the active entry otherwise so
/// programmatic redirects do not flood Back history.
///
/// Because `render()` emits the destination UI in the same frame, path changes reset scroll offsets to the top and
/// `#fragment` targets scroll on this frame's solve, while the next `render()` observes the updated `Frame::route()` with
/// `Frame::is_route_changed()` set. Navigating to the route already on screen leaves the View unchanged and preserves any
/// pending push activation. If called multiple times in one frame, the last call wins. `route` is copied immediately and
/// may live on the stack. Empty, overlong (`> 4096` bytes), or invalid routes leave the current route unchanged and log a
/// warning to the DevTools Console.
pub fn navigate(route: &str) {
    write_route(route, 0);
}

/// Updates the current route to `route` (resolved like [`navigate`]) and replaces the active history entry without
/// pushing. Existing scroll offsets stay untouched, even when the path or `#fragment` changes.
pub fn replace_route(route: &str) {
    write_route(route, SQE_REPLACE_ROUTE);
}

#[derive(Copy, Clone)]
pub(crate) struct NetHooks {
    pub(crate) finish_frame: unsafe fn(*mut FrameContext),
}

/// Appends `sqe` to this frame's submission list and returns `true` if queued. A route or scroll submission overwrites
/// any earlier submission with the same opcode in this frame.
pub(crate) fn submit(sqe: Sqe) -> bool {
    let replaces = sqe.op == OP_NAVIGATE_ROUTE || sqe.op == OP_SCROLL_INTO_VIEW;
    // @SAFETY A guest runs on one thread, `len` stays at most `MAX_SQES`, and every slot read or written lies below it
    // inside `SQE_BUF`
    unsafe {
        (&raw mut NET_HOOKS).write(Some(NetHooks {
            finish_frame: write_sqe_list,
        }));
        let buf = (&raw mut SQE_BUF).cast::<Sqe>();
        let len = (&raw const SQE_LEN).read();
        let same_op = if replaces {
            (0..len).find(|&at| (*buf.add(at as usize)).op == sqe.op)
        } else {
            None
        };
        let at = same_op.unwrap_or(len);
        if at == MAX_SQES {
            return false;
        }
        buf.add(at as usize).write(sqe);
        if at == len {
            (&raw mut SQE_LEN).write(len + 1);
        }
    }
    true
}

fn write_route(route: &str, flags: u16) {
    let [path_ptr, path_len] = if route.is_empty() {
        [0, 0]
    } else if route.len() > MAX_ROUTE_LEN {
        [0, MAX_ROUTE_LEN as u32 + 1]
    } else {
        let buf = (&raw mut ROUTE_BUF).cast::<u8>();
        // @SAFETY `route` holds at most `MAX_ROUTE_LEN` bytes, the size of `ROUTE_BUF`, a guest runs on one thread, and
        // `route` cannot point into `ROUTE_BUF`, which a reference does not reach
        unsafe { ptr::copy_nonoverlapping(route.as_ptr(), buf, route.len()) };
        [buf.addr() as u32, route.len() as u32]
    };
    submit(Sqe {
        op: OP_NAVIGATE_ROUTE,
        flags,
        path_ptr,
        path_len,
        ..Sqe::default()
    });
}

// Names the requests of the frame in `FrameContext`, which the Host reads once `render()` returns, and starts the list
// of the next frame. The requests stay in `SQE_BUF` until the next frame writes over them
unsafe fn write_sqe_list(ctx: *mut FrameContext) {
    // @SAFETY `run_frame` passes the FrameContext of the frame after `render` returned, and a guest runs on one thread
    unsafe {
        let len = (&raw const SQE_LEN).read();
        (*ctx).sqe_offset = if len == 0 {
            0
        } else {
            (&raw const SQE_BUF).addr() as u32
        };
        (*ctx).sqe_count = len as u16;
        (&raw mut SQE_LEN).write(0);
    }
}
