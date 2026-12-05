use bytes::Bytes;

use super::*;

// Catches a datagram split from its receive batch, which keeps the allocation of the whole batch alive while
// `quinn-proto` holds one STREAM frame of it
#[test]
fn each_datagram_of_a_receive_batch_owns_its_allocation() {
    let batch: Vec<u8> = (0..3 * 990 + 10).map(|at| at as u8).collect();
    let mut slots = DatagramSlots::new();
    let mut datagrams: Vec<Bytes> = Vec::new();
    split_datagrams(&batch, 990, &mut slots, |datagram| {
        datagrams.push(datagram.freeze());
    });
    drop(slots);
    let lens: Vec<usize> = datagrams.iter().map(Bytes::len).collect();
    assert_eq!(lens, [990, 990, 990, 10]);
    assert!(datagrams.iter().all(Bytes::is_unique));
    assert_eq!(datagrams.concat(), batch);
}

// Catches a slot that writes a datagram into a buffer whose earlier datagram is still held, or into a buffer of twice
// the length of the datagram or more, and a slot that allocates again for a datagram whose buffer was dropped
#[test]
fn a_slot_takes_its_buffer_back_once_its_datagram_drops_and_only_for_a_datagram_near_its_size() {
    let batch = vec![7u8; 2 * 990];
    let mut slots = DatagramSlots::new();
    let mut first = Vec::new();
    split_datagrams(&batch, 990, &mut slots, |datagram| first.push(datagram));
    let addresses: Vec<*const u8> = first.iter().map(|datagram| datagram.as_ptr()).collect();
    let held = first.pop().unwrap();
    drop(first);
    slots.next = 0;
    let mut second = Vec::new();
    split_datagrams(&batch, 990, &mut slots, |datagram| second.push(datagram));
    assert_eq!(second[0].as_ptr(), addresses[0]);
    assert_ne!(second[1].as_ptr(), addresses[1]);
    assert_eq!(held.as_ptr(), addresses[1]);
    drop(second);
    slots.next = 0;
    let small = slots.copy(&[1; 495]);
    assert_ne!(small.as_ptr(), addresses[0]);
    assert_eq!(&small[..], &[1; 495]);
}
