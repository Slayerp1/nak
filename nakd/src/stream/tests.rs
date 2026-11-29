use std::sync::mpsc::{self, Receiver};

use mio::{Poll, Token, Waker};

use super::*;
use crate::core::TcpId;
use crate::limits::SharedLimits;
use crate::startup::ServerLimits;
use crate::test_support::{NOW, build_test_sizing};

const TARGET: ExchangeTarget = ExchangeTarget::Tcp {
    id: TcpId(0),
    stream_id: 1,
};

#[test]
fn a_push_wakes_the_io_thread_once_per_drain_to_empty_and_a_dropped_writer_wakes_it_for_the_fin() {
    let mut bench = QueueBench::new();
    let (writer, feed) = bench.open();

    assert_eq!(writer.try_send_chunk(&b"a"[..]), Ok(()));
    assert_eq!(
        bench.count_ready(),
        0,
        "the flag starts set until the stream opens"
    );
    assert_eq!(take(&feed), (b"a".to_vec(), false));
    assert!(feed.take_chunk().is_none());

    assert_eq!(writer.try_send_chunk(&b"b"[..]), Ok(()));
    assert_eq!(writer.try_send_chunk(&b"c"[..]), Ok(()));
    assert_eq!(
        bench.count_ready(),
        1,
        "a burst after a drain to empty sends one"
    );
    assert_eq!(take(&feed), (b"bc".to_vec(), false));
    assert_eq!(writer.try_send_chunk(&b"x"[..]), Ok(()));
    assert_eq!(
        bench.count_ready(),
        0,
        "the I/O thread takes again before it clears the flag"
    );
    assert_eq!(take(&feed), (b"x".to_vec(), false));
    assert!(feed.take_chunk().is_none());

    let first = vec![b'd'; COPY_LIMIT];
    assert_eq!(writer.try_send_chunk(first.clone()), Ok(()));
    assert_eq!(writer.try_send_chunk(&b"e"[..]), Ok(()));
    assert_eq!(bench.count_ready(), 1);
    assert_eq!(take(&feed), (first, false));
    assert_eq!(writer.try_send_chunk(&b"f"[..]), Ok(()));
    assert_eq!(
        bench.count_ready(),
        0,
        "a push into a queue the I/O thread still drains"
    );
    assert_eq!(take(&feed), (b"ef".to_vec(), false));
    assert!(feed.take_chunk().is_none());

    assert_eq!(writer.try_send_chunk(Bytes::new()), Ok(()));
    assert_eq!(bench.count_ready(), 0, "a chunk of 0 B does not wake");
    drop(writer);
    assert_eq!(
        bench.count_ready(),
        1,
        "a drop on a drained queue wakes for the FIN"
    );
    assert_eq!(take(&feed), (Vec::new(), true));
    assert_eq!(bench.shared.memory_used(), 0);
}

#[test]
fn a_writer_dropped_with_queued_chunks_ends_on_its_last_chunk_and_a_dropped_feed_closes_the_writer_and_frees_the_queue()
 {
    let mut bench = QueueBench::new();
    let (writer, feed) = bench.open();
    assert_eq!(writer.try_send_msg(&b"hi"[..]), Ok(()));
    drop(writer);
    assert_eq!(bench.count_ready(), 0);
    assert_eq!(take(&feed), (b"\x02\x00\x00\x00hi".to_vec(), true));

    let (writer, feed) = bench.open();
    assert_eq!(writer.try_send_chunk(vec![7u8; 1000]), Ok(()));
    assert_eq!(bench.shared.memory_used(), 1000);
    drop(feed);
    assert_eq!(bench.shared.memory_used(), 0);
    assert!(writer.is_closed());
    assert_eq!(writer.try_send_chunk(&b"late"[..]), Err(SendError::Closed));
    drop(writer);
    assert_eq!(bench.count_ready(), 0);
}

#[test]
fn a_queue_full_of_one_byte_chunks_or_empty_messages_holds_a_few_items_and_frees_its_tail_on_the_drain()
 {
    let mut bench = QueueBench::new();
    for is_msg in [false, true] {
        let (writer, feed) = bench.open();
        let push = || {
            if is_msg {
                writer.try_send_msg(Bytes::new())
            } else {
                writer.try_send_chunk(&b"x"[..])
            }
        };
        while push().is_ok() {}
        assert!(matches!(push(), Err(SendError::Full(_))));
        {
            let state = writer.0.lock();
            assert!(
                state.chunks.len() <= MAX_QUEUE_BYTES / MAX_TAIL_LEN,
                "{}",
                state.chunks.len()
            );
            assert!(
                state.tail.capacity() <= MAX_TAIL_LEN,
                "{}",
                state.tail.capacity()
            );
        }
        while feed.take_chunk().is_some() {}
        assert_eq!(writer.0.lock().tail.capacity(), 0);
        assert_eq!(bench.shared.memory_used(), 0);
    }
}

#[test]
fn a_message_of_the_copy_limit_reaches_the_feed_as_the_allocation_the_hub_pushed_after_its_prefix()
{
    let mut bench = QueueBench::new();
    let (writer, feed) = bench.open();
    let payload = Bytes::from(vec![9u8; COPY_LIMIT]);
    let pointer = payload.as_ptr();
    assert_eq!(writer.try_send_msg(payload), Ok(()));
    let prefix = feed.take_chunk().unwrap();
    assert_eq!(&prefix.bytes[..], &(COPY_LIMIT as u32).to_le_bytes()[..]);
    let body = feed.take_chunk().unwrap();
    assert_eq!(
        (body.bytes.as_ptr(), body.bytes.len()),
        (pointer, COPY_LIMIT)
    );
}

#[test]
fn a_small_chunk_after_a_large_one_arrives_before_the_fin_of_a_dropped_writer() {
    let mut bench = QueueBench::new();
    let (writer, feed) = bench.open();
    let large = vec![1u8; 2 * COPY_LIMIT];
    assert_eq!(writer.try_send_chunk(large.clone()), Ok(()));
    assert_eq!(writer.try_send_chunk(&b"small"[..]), Ok(()));
    drop(writer);
    assert_eq!(take(&feed), (large, false));
    assert_eq!(take(&feed), (b"small".to_vec(), true));
}

struct QueueBench {
    shared: Arc<SharedLimits>,
    ready: CompletionSender,
    ready_rx: Receiver<Completion>,
    _poll: Poll,
}

impl QueueBench {
    fn new() -> Self {
        let limits = ServerLimits::default();
        let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NOW + 3600, NOW);
        let poll = Poll::new().unwrap();
        let waker = Arc::new(Waker::new(poll.registry(), Token(0)).unwrap());
        let (ready_tx, ready_rx) = mpsc::channel();
        Self {
            shared,
            ready: CompletionSender::new(ready_tx, waker),
            ready_rx,
            _poll: poll,
        }
    }

    fn open(&mut self) -> (StreamWriter, StreamFeed) {
        let memory = self.shared.charge_waiting(None, 0);
        open_stream(memory, TARGET, self.ready.clone())
    }

    fn count_ready(&mut self) -> usize {
        self.ready_rx
            .try_iter()
            .filter(|completion| matches!(completion, Completion::StreamReady(target) if *target == TARGET))
            .count()
    }
}

fn take(feed: &StreamFeed) -> (Vec<u8>, bool) {
    let chunk = feed.take_chunk().expect("queued bytes");
    (chunk.bytes.to_vec(), chunk.is_last)
}
