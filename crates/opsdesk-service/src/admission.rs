//! 未鉴权握手配额：全局 64、每 IP 8、单消息 128 KiB、30 s 宽限。
//!
//! 该模块只保留计数器，不为每个连接分配消息缓冲；握手消息的实际上限由
//! `aerlyn_wire::channel::MAX_HANDSHAKE_CONTROL_LEN` 和通道读取器共同约束。

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const UNAUTH_GLOBAL_LIMIT: usize = 64;
pub const UNAUTH_PER_IP_LIMIT: usize = 8;
pub const UNAUTH_MESSAGE_BYTES: usize = 128 << 10;
pub const UNAUTH_GRACE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionError {
    GlobalLimit,
    PerIpLimit,
}

impl fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GlobalLimit => f.write_str("global unauthenticated handshake limit reached"),
            Self::PerIpLimit => f.write_str("per-ip unauthenticated handshake limit reached"),
        }
    }
}

impl std::error::Error for AdmissionError {}

#[derive(Debug)]
struct State {
    next_id: u64,
    global: usize,
    by_ip: BTreeMap<IpAddr, usize>,
    leases: BTreeMap<u64, (IpAddr, Instant)>,
}

impl State {
    fn prune(&mut self, now: Instant, grace: Duration) {
        let expired: Vec<u64> = self
            .leases
            .iter()
            .filter_map(|(id, (_, since))| {
                now.checked_duration_since(*since)
                    .filter(|age| *age >= grace)
                    .map(|_| *id)
            })
            .collect();
        for id in expired {
            if let Some((ip, _)) = self.leases.remove(&id) {
                if let Some(count) = self.by_ip.get_mut(&ip) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        self.by_ip.remove(&ip);
                    }
                }
                self.global = self.global.saturating_sub(1);
            }
        }
    }
}

/// 可在多个 accept 线程间克隆；所有克隆共享同一配额。
#[derive(Debug, Clone)]
pub struct AdmissionLimiter {
    inner: Arc<Mutex<State>>,
    global_limit: usize,
    per_ip_limit: usize,
    grace: Duration,
}

impl Default for AdmissionLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl AdmissionLimiter {
    pub fn new() -> Self {
        Self::with_limits(UNAUTH_GLOBAL_LIMIT, UNAUTH_PER_IP_LIMIT, UNAUTH_GRACE)
    }

    pub fn with_limits(global_limit: usize, per_ip_limit: usize, grace: Duration) -> Self {
        assert!(global_limit > 0, "global limit must be positive");
        assert!(per_ip_limit > 0, "per-ip limit must be positive");
        Self {
            inner: Arc::new(Mutex::new(State {
                next_id: 0,
                global: 0,
                by_ip: BTreeMap::new(),
                leases: BTreeMap::new(),
            })),
            global_limit,
            per_ip_limit,
            grace,
        }
    }

    /// 在握手开始前调用。返回值必须活到握手结束；Drop 会释放配额。
    pub fn try_admit(&self, peer: IpAddr, now: Instant) -> Result<AdmissionLease, AdmissionError> {
        let mut state = self.inner.lock().expect("admission lock poisoned");
        state.prune(now, self.grace);
        if state.global >= self.global_limit {
            return Err(AdmissionError::GlobalLimit);
        }
        if state.by_ip.get(&peer).copied().unwrap_or(0) >= self.per_ip_limit {
            return Err(AdmissionError::PerIpLimit);
        }
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1);
        state.global += 1;
        *state.by_ip.entry(peer).or_insert(0) += 1;
        state.leases.insert(id, (peer, now));
        Ok(AdmissionLease {
            inner: Arc::clone(&self.inner),
            id,
        })
    }

    pub fn active(&self) -> usize {
        self.inner.lock().expect("admission lock poisoned").global
    }

    pub fn active_for(&self, peer: IpAddr) -> usize {
        self.inner
            .lock()
            .expect("admission lock poisoned")
            .by_ip
            .get(&peer)
            .copied()
            .unwrap_or(0)
    }

    /// 计数器本身的内存上界；消息体不在这里保留。
    pub fn retained_bytes(&self) -> usize {
        let state = self.inner.lock().expect("admission lock poisoned");
        state.leases.len()
            * (std::mem::size_of::<u64>()
                + std::mem::size_of::<IpAddr>()
                + std::mem::size_of::<Instant>())
    }
}

#[derive(Debug)]
pub struct AdmissionLease {
    inner: Arc<Mutex<State>>,
    id: u64,
}

impl Drop for AdmissionLease {
    fn drop(&mut self) {
        let mut state = self.inner.lock().expect("admission lock poisoned");
        if let Some((ip, _)) = state.leases.remove(&self.id) {
            if let Some(count) = state.by_ip.get_mut(&ip) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    state.by_ip.remove(&ip);
                }
            }
            state.global = state.global.saturating_sub(1);
        }
    }
}

pub fn handshake_message_within_limit(len: usize) -> bool {
    len > 0 && len <= UNAUTH_MESSAGE_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(n: u32) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, (n / 256) as u8, (n % 256) as u8))
    }

    #[test]
    fn global_and_per_ip_limits_are_enforced_and_released() {
        let limiter = AdmissionLimiter::new();
        let peer = ip(1);
        let mut leases = Vec::new();
        for _ in 0..UNAUTH_PER_IP_LIMIT {
            leases.push(limiter.try_admit(peer, Instant::now()).unwrap());
        }
        assert_eq!(
            limiter.try_admit(peer, Instant::now()).unwrap_err(),
            AdmissionError::PerIpLimit
        );
        drop(leases.pop());
        limiter.try_admit(peer, Instant::now()).unwrap();
        drop(leases);

        let mut all = Vec::new();
        for n in 0..UNAUTH_GLOBAL_LIMIT {
            all.push(
                limiter
                    .try_admit(ip(1000 + n as u32), Instant::now())
                    .unwrap(),
            );
        }
        assert_eq!(
            limiter.try_admit(ip(9000), Instant::now()).unwrap_err(),
            AdmissionError::GlobalLimit
        );
    }

    #[test]
    fn stale_lease_is_pruned_after_grace() {
        let limiter = AdmissionLimiter::with_limits(2, 1, Duration::from_millis(10));
        let peer = ip(2);
        let old = limiter.try_admit(peer, Instant::now()).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let fresh = limiter.try_admit(peer, Instant::now()).unwrap();
        assert_eq!(limiter.active_for(peer), 1);
        drop(old);
        drop(fresh);
    }

    #[test]
    fn admission_state_stays_below_eight_mib() {
        let limiter = AdmissionLimiter::new();
        let before = process_working_set();
        let leases: Vec<_> = (0..UNAUTH_GLOBAL_LIMIT)
            .map(|n| {
                limiter
                    .try_admit(ip(2000 + n as u32), Instant::now())
                    .unwrap()
            })
            .collect();
        let after = process_working_set();
        assert!(limiter.retained_bytes() <= 8 << 20);
        assert_eq!(limiter.active(), UNAUTH_GLOBAL_LIMIT);
        if let (Some(before), Some(after)) = (before, after) {
            assert!(
                after.saturating_sub(before) <= 8 << 20,
                "admission flood grew working set by {} bytes",
                after.saturating_sub(before)
            );
        }
        drop(leases);
        assert_eq!(limiter.active(), 0);
    }

    #[cfg(windows)]
    fn process_working_set() -> Option<usize> {
        use windows_sys::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let mut counters = unsafe { std::mem::zeroed::<PROCESS_MEMORY_COUNTERS>() };
        let ok = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
        };
        (ok != 0).then_some(counters.WorkingSetSize)
    }

    #[cfg(not(windows))]
    fn process_working_set() -> Option<usize> {
        None
    }

    #[test]
    fn unauthenticated_message_limit_is_128_kib() {
        assert!(!handshake_message_within_limit(0));
        assert!(handshake_message_within_limit(UNAUTH_MESSAGE_BYTES));
        assert!(!handshake_message_within_limit(UNAUTH_MESSAGE_BYTES + 1));
    }
}
