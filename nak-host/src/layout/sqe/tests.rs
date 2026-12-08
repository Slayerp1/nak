use super::*;
use crate::layout::tests::TestArena;
use crate::sim_world::SplitMix64;

// Catches a cause named for a request that `check_sqe` takes, and a request it refuses that gets `Unnamed`, over requests
// of every op with up to three fields moved to the edges of their rules. `Unnamed` appears only for a request the check
// takes, which Pass 0 does not refuse.
#[test]
fn the_cause_of_a_refused_request_is_named_exactly_when_the_check_refuses_it() {
    let arena = TestArena::new();
    let layout = arena.layout;
    let view = arena.view();
    let readable_tail = view.calculate_readable_tail(256);
    let heap = layout.heap_offset;
    let network = |op| Sqe {
        user_data: 1,
        op,
        path_offset: heap,
        path_len: 2,
        recv_offset: heap + 4096,
        recv_len: 64,
        ..Sqe::default()
    };
    let path = |op| Sqe {
        op,
        path_offset: heap,
        path_len: 2,
        ..Sqe::default()
    };
    let templates = [
        network(OP_QUERY),
        network(OP_ACTION),
        network(OP_STREAM_OPEN),
        Sqe {
            path_offset: 0,
            path_len: 0,
            handle: 9,
            ..network(OP_STREAM_READ)
        },
        Sqe {
            user_data: 1,
            op: OP_CANCEL,
            ..Sqe::default()
        },
        path(OP_NAVIGATE_ROUTE),
        Sqe {
            user_data: 5,
            op: OP_SCROLL_INTO_VIEW,
            ..Sqe::default()
        },
        path(OP_LOG_INFO),
        path(OP_LOG_WARNING),
        path(OP_LOG_ERROR),
    ];
    let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
    let offsets = [
        0,
        8,
        heap,
        heap + 4096,
        heap + layout.heap_size - 2,
        layout.rodata_offset,
        layout.stack_offset,
        frame_end - 128,
        u32::MAX - 1,
    ];
    let lens = [
        0,
        1,
        2,
        64,
        MAX_LOG_BYTES as u32,
        MAX_LOG_BYTES as u32 + 1,
        MAX_ROUTE_BYTES as u32 + 1,
        MAX_SQE_META_BYTES as u32 + 1,
        MAX_SQE_RECV_BYTES,
        MAX_SQE_RECV_BYTES + 1,
    ];
    let flags = [
        0,
        SQE_NO_0RTT,
        SQE_DROP_ERROR_BODY,
        SQE_QUIC_ONLY,
        SQE_REPLACE_ROUTE,
        SQE_SCROLL_START,
        1 << 15,
    ];
    let mut random = SplitMix64::new(0x2545_F491_4F6C_DD1D);
    let mut counts = [0; 2];
    for _ in 0..200_000 {
        let mut sqe = templates[random.pick(templates.len())];
        for _ in 0..random.pick(4) {
            let offset = offsets[random.pick(offsets.len())];
            let len = lens[random.pick(lens.len())];
            match random.pick(16) {
                0 => sqe.user_data = [0, 1, 2, DISABLED_ID][random.pick(4)],
                1 => sqe.op = random.pick(13) as u16,
                2 => sqe.flags = flags[random.pick(flags.len())],
                3 => sqe.handle = [0, 9][random.pick(2)],
                4 => sqe.timeout_ms = [0, 1][random.pick(2)],
                5 => sqe.path_offset = offset,
                6 => sqe.path_len = len,
                7 => sqe.meta_offset = offset,
                8 => sqe.meta_len = len,
                9 => sqe.send_offset = offset,
                10 => sqe.send_len = len,
                11 => sqe.recv_offset = offset,
                12 => sqe.recv_len = len,
                13 => sqe.content_type = [0, 1, 256][random.pick(3)],
                14 => sqe.reserved0 = 1,
                _ => sqe.reserved1 = 1,
            }
        }
        let is_taken = check_sqe(&sqe, &view, readable_tail).is_some();
        let refusal = find_sqe_refusal(&sqe, &view, readable_tail);
        assert_eq!(refusal == SqeRefusal::Unnamed, is_taken, "{sqe:?} {refusal:?}");
        counts[usize::from(is_taken)] += 1;
    }
    assert!(counts.iter().all(|&count| count > 10_000), "{counts:?}");
}
