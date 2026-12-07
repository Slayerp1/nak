use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::IpKey;

/// The asks that wait at one gate. The head is the front ask with the smallest `(finish, in_flight, seq)` among the
/// front asks of the addresses, and `vtime` follows the smallest start among them.
#[rustfmt::skip]
pub(crate) struct GateLine<T> {
    entries          : HashMap<IpKey, LineEntry<T>>,
    by_finish        : BTreeMap<OrderKey, IpKey>,
    by_start         : BTreeMap<OrderKey, IpKey>,
    by_idle          : BTreeSet<IdleKey>,
    vtime            : u64,
    forgotten_finish : u64,
    next_seq         : u64,
    len              : usize,
    max_entries      : usize,
}

impl<T> GateLine<T> {
    pub(crate) fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            by_finish: BTreeMap::new(),
            by_start: BTreeMap::new(),
            by_idle: BTreeSet::new(),
            vtime: 0,
            forgotten_finish: 0,
            next_seq: 0,
            len: 0,
            max_entries,
        }
    }

    /// Enters an ask of `key`. An address without a waiting ask takes the flag that `read_in_flight` reads from the
    /// ask, whether it runs work at the gate, and an address with one keeps its flag without a read.
    pub(crate) fn enter(
        &mut self,
        key: IpKey,
        need: usize,
        read_in_flight: impl FnOnce(&T) -> bool,
        payload: T,
    ) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            self.trim(self.max_entries.saturating_sub(1));
        }
        let forgotten_finish = self.forgotten_finish;
        let entry = self
            .entries
            .entry(key)
            .or_insert_with(|| LineEntry::new(forgotten_finish));
        if entry.asks.is_empty() {
            self.by_idle.remove(&IdleKey {
                last_finish: entry.last_finish,
                key,
            });
            entry.in_flight = read_in_flight(&payload);
        }
        entry.asks.insert(
            seq,
            LineAsk {
                key,
                seq,
                need,
                payload,
            },
        );
        self.len += 1;
        if entry.asks.len() == 1 {
            self.tag_front(key);
        }
        seq
    }

    pub(crate) fn head(&self) -> Option<&LineAsk<T>> {
        let (order, key) = self.by_finish.first_key_value()?;
        self.entries.get(key)?.asks.get(&order.seq)
    }

    /// Takes the head out. The next ask of its address takes the flag that `read_in_flight` reads from the passed ask
    /// after the pass and only when such an ask waits, since the line does not know its gate.
    pub(crate) fn pass_head(&mut self, read_in_flight: impl FnOnce(&T) -> bool) -> Option<T> {
        let key = *self.by_finish.first_key_value()?.1;
        self.untag_front(key);
        let entry = self.entries.get_mut(&key)?;
        let (_, ask) = entry.asks.pop_first()?;
        entry.last_finish = entry.finish;
        if !entry.asks.is_empty() {
            entry.in_flight = read_in_flight(&ask.payload);
        }
        self.len -= 1;
        if !self.clear_if_empty() {
            self.tag_next_or_idle(key);
        }
        Some(ask.payload)
    }

    /// Takes the ask `seq` of `key` out, with `last_finish` of the address as it was. When it was the front ask of its
    /// address, the next ask gets its tags and can become the head.
    pub(crate) fn remove(&mut self, key: IpKey, seq: u64) -> Option<RemovedAsk<T>> {
        let head = self.head_seq();
        let entry = self.entries.get(&key)?;
        if !entry.asks.contains_key(&seq) {
            return None;
        }
        let is_front = entry.asks.keys().next() == Some(&seq);
        if is_front {
            self.untag_front(key);
        }
        let ask = self.entries.get_mut(&key)?.asks.remove(&seq)?;
        self.len -= 1;
        if is_front && !self.clear_if_empty() {
            self.tag_next_or_idle(key);
        }
        Some(RemovedAsk {
            payload: ask.payload,
            changes_head: self.head_seq() != head,
        })
    }

    /// Takes out every ask of `key` whose payload `accepts` reads true and returns them in the order of `seq`, with
    /// `last_finish` of the address as it was. When the front ask of the address left, the next one gets its tags once.
    pub(crate) fn remove_asks(&mut self, key: IpKey, accepts: impl Fn(&T) -> bool) -> Vec<T> {
        let Some(entry) = self.entries.get(&key) else {
            return Vec::new();
        };
        let seqs: Vec<u64> = entry
            .asks
            .values()
            .filter(|ask| accepts(&ask.payload))
            .map(|ask| ask.seq)
            .collect();
        let is_front = seqs.first() == entry.asks.keys().next();
        if is_front {
            self.untag_front(key);
        }
        let Some(entry) = self.entries.get_mut(&key) else {
            return Vec::new();
        };
        let removed: Vec<T> = seqs
            .iter()
            .filter_map(|seq| entry.asks.remove(seq))
            .map(|ask| ask.payload)
            .collect();
        self.len -= removed.len();
        if is_front && !self.clear_if_empty() {
            self.tag_next_or_idle(key);
        }
        removed
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Orders the front ask of `key` as an address without running work, with its tags kept, once the work that set
    /// its flag ended. Returns whether the head changed.
    pub(crate) fn clear_in_flight(&mut self, key: IpKey) -> bool {
        if !self.entries.get(&key).is_some_and(|entry| entry.in_flight) {
            return false;
        }
        let head = self.head_seq();
        self.untag_front(key);
        let Some(entry) = self.entries.get_mut(&key) else {
            return false;
        };
        entry.in_flight = false;
        if let Some(&seq) = entry.asks.keys().next() {
            self.by_finish.insert(entry.order_key(entry.finish, seq), key);
            self.by_start.insert(entry.order_key(entry.start, seq), key);
        }
        self.head_seq() != head
    }

    fn head_seq(&self) -> Option<u64> {
        self.by_finish.first_key_value().map(|(order, _)| order.seq)
    }

    fn tag_front(&mut self, key: IpKey) {
        // The clock moves to the smallest start among the front asks that wait, so it does not pass an ask that waits
        if let Some((order, _)) = self.by_start.first_key_value() {
            self.vtime = self.vtime.max(order.tag);
        }
        let Some(entry) = self.entries.get_mut(&key) else {
            return;
        };
        let Some((&seq, ask)) = entry.asks.first_key_value() else {
            return;
        };
        entry.start = self.vtime.max(entry.last_finish);
        entry.finish = entry.start + ask.need.max(1) as u64;
        self.by_finish.insert(entry.order_key(entry.finish, seq), key);
        self.by_start.insert(entry.order_key(entry.start, seq), key);
    }

    fn untag_front(&mut self, key: IpKey) {
        let Some(entry) = self.entries.get(&key) else {
            return;
        };
        let Some(&seq) = entry.asks.keys().next() else {
            return;
        };
        self.by_finish.remove(&entry.order_key(entry.finish, seq));
        self.by_start.remove(&entry.order_key(entry.start, seq));
    }

    fn tag_next_or_idle(&mut self, key: IpKey) {
        let Some(entry) = self.entries.get(&key) else {
            return;
        };
        if entry.asks.is_empty() {
            self.by_idle.insert(IdleKey {
                last_finish: entry.last_finish,
                key,
            });
            self.trim(self.max_entries);
        } else {
            self.tag_front(key);
        }
    }

    /// Forgets the idle entries with the smallest `last_finish` while the map holds more than `target` entries, and
    /// lifts `forgotten_finish` to them, so an address the line forgot returns at its own `last_finish` or later.
    fn trim(&mut self, target: usize) {
        while self.entries.len() > target {
            let Some(idle) = self.by_idle.pop_first() else {
                return;
            };
            self.entries.remove(&idle.key);
            self.forgotten_finish = self.forgotten_finish.max(idle.last_finish);
        }
    }

    /// Clears the line when its last waiting ask left. `seq` keeps counting, so a `seq` names one ask for the life of
    /// the process.
    fn clear_if_empty(&mut self) -> bool {
        if self.len > 0 {
            return false;
        }
        debug_assert!(self.by_finish.is_empty() && self.by_start.is_empty());
        self.entries.clear();
        self.by_idle.clear();
        self.vtime = 0;
        self.forgotten_finish = 0;
        true
    }
}

/// One waiting ask. Its address and its `seq` name it for the life of the process.
pub(crate) struct LineAsk<T> {
    pub(crate) key: IpKey,
    pub(crate) seq: u64,
    pub(crate) need: usize,
    pub(crate) payload: T,
}

pub(crate) struct RemovedAsk<T> {
    pub(crate) payload: T,
    pub(crate) changes_head: bool,
}

/// The asks of one address. `in_flight` holds whether the address ran work at the gate when it entered the line or when
/// its last ask passed, until the end of that work clears it, so at an equal finish an address without running work goes
/// first.
#[rustfmt::skip]
struct LineEntry<T> {
    last_finish : u64,
    start       : u64,
    finish      : u64,
    in_flight   : bool,
    asks        : BTreeMap<u64, LineAsk<T>>,
}

impl<T> LineEntry<T> {
    fn new(last_finish: u64) -> Self {
        Self {
            last_finish,
            start: 0,
            finish: 0,
            in_flight: false,
            asks: BTreeMap::new(),
        }
    }

    fn order_key(&self, tag: u64, seq: u64) -> OrderKey {
        OrderKey {
            tag,
            in_flight: self.in_flight,
            seq,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct OrderKey {
    tag: u64,
    in_flight: bool,
    seq: u64,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct IdleKey {
    last_finish: u64,
    key: IpKey,
}

#[cfg(test)]
impl<T> GateLine<T> {
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn max_entries(&self) -> usize {
        self.max_entries
    }
}

#[cfg(test)]
mod tests;
