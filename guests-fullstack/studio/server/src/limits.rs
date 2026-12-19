use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

const BURST_SECONDS: f64 = 2.0;
const BUCKET_IDLE: Duration = Duration::from_secs(60);

pub(crate) struct WriteBuckets {
    per_second: f64,
    burst: f64,
    buckets: HashMap<AddressKey, Bucket>,
}

impl WriteBuckets {
    pub(crate) fn new(writes_per_second: u32) -> WriteBuckets {
        let per_second = f64::from(writes_per_second);
        WriteBuckets {
            per_second,
            burst: per_second * BURST_SECONDS,
            buckets: HashMap::new(),
        }
    }

    pub(crate) fn take(&mut self, ip: IpAddr, now: Instant) -> bool {
        let burst = self.burst;
        let bucket = self.buckets.entry(AddressKey::from_ip(ip)).or_insert(Bucket {
            tokens: burst,
            last: now,
        });
        let refill = now.saturating_duration_since(bucket.last).as_secs_f64() * self.per_second;
        bucket.tokens = (bucket.tokens + refill).min(burst);
        bucket.last = now;
        if bucket.tokens < 1.0 {
            return false;
        }
        bucket.tokens -= 1.0;
        true
    }

    pub(crate) fn remove_idle(&mut self, now: Instant) {
        self.buckets
            .retain(|_, bucket| now.saturating_duration_since(bucket.last) < BUCKET_IDLE);
    }
}

// An IPv4 address, and an IPv4 address inside IPv6, counts alone, and IPv6 counts by its /56, as nakd counts them
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum AddressKey {
    V4(u32),
    V6Prefix(u64),
}

impl AddressKey {
    fn from_ip(ip: IpAddr) -> AddressKey {
        match ip.to_canonical() {
            IpAddr::V4(v4) => AddressKey::V4(u32::from_be_bytes(v4.octets())),
            IpAddr::V6(v6) => {
                let [a, b, c, d, e, f, g, ..] = v6.octets();
                AddressKey::V6Prefix(u64::from_be_bytes([a, b, c, d, e, f, g, 0]))
            }
        }
    }
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    const FIRST: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    const SECOND: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));

    #[test]
    fn refuses_writes_past_the_burst_and_refills_with_time() {
        let mut buckets = WriteBuckets::new(40);
        let start = Instant::now();
        for _ in 0..80 {
            assert!(buckets.take(FIRST, start));
        }
        assert!(!buckets.take(FIRST, start));
        assert!(buckets.take(SECOND, start));
        let later = start + Duration::from_millis(100);
        for _ in 0..4 {
            assert!(buckets.take(FIRST, later));
        }
        assert!(!buckets.take(FIRST, later));
    }

    #[test]
    fn forgets_idle_addresses() {
        let mut buckets = WriteBuckets::new(40);
        let start = Instant::now();
        buckets.take(FIRST, start);
        buckets.remove_idle(start + BUCKET_IDLE);
        assert!(buckets.buckets.is_empty());
    }
}
