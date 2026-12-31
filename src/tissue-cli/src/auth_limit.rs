use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const DEFAULT_MAX_FAILURES: usize = 10;
const DEFAULT_FAILURE_WINDOW_SECS: u64 = 15 * 60;
const REQUEST_LIMIT: usize = 100;
const REQUEST_WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum AuthKey {
    Ip(IpAddr),
    #[allow(dead_code)]
    Login {
        ip: IpAddr,
        username: String,
    },
}

#[derive(Default)]
struct State {
    failures: HashMap<AuthKey, VecDeque<Instant>>,
    requests: HashMap<IpAddr, VecDeque<Instant>>,
}

#[derive(Clone)]
pub struct AuthLimiter {
    state: Arc<Mutex<State>>,
    max_failures: usize,
    failure_window: Duration,
}

impl AuthLimiter {
    pub fn from_env() -> Self {
        let max_failures = std::env::var("TISSUE_LOGIN_MAX_FAILURES")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_MAX_FAILURES);
        let window_secs = std::env::var("TISSUE_LOGIN_WINDOW_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_FAILURE_WINDOW_SECS);
        Self::new(max_failures, Duration::from_secs(window_secs))
    }

    fn new(max_failures: usize, failure_window: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            max_failures,
            failure_window,
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>, String> {
        self.state
            .lock()
            .map_err(|_| "auth limiter lock poisoned".to_string())
    }

    pub fn check_request(&self, ip: IpAddr) -> Result<Option<Duration>, String> {
        self.check_request_at(ip, Instant::now())
    }

    fn check_request_at(&self, ip: IpAddr, now: Instant) -> Result<Option<Duration>, String> {
        let mut state = self.lock()?;
        let entries = state.requests.entry(ip).or_default();
        prune(entries, REQUEST_WINDOW, now);
        if entries.len() >= REQUEST_LIMIT {
            return Ok(Some(retry_after(entries, REQUEST_WINDOW, now)));
        }
        entries.push_back(now);
        Ok(None)
    }

    pub fn check_failure(&self, key: &AuthKey) -> Result<Option<Duration>, String> {
        self.check_failure_at(key, Instant::now())
    }

    fn check_failure_at(&self, key: &AuthKey, now: Instant) -> Result<Option<Duration>, String> {
        let mut state = self.lock()?;
        let entries = state.failures.entry(key.clone()).or_default();
        prune(entries, self.failure_window, now);
        if entries.len() >= self.max_failures {
            return Ok(Some(retry_after(entries, self.failure_window, now)));
        }
        Ok(None)
    }

    pub fn record_failure(&self, key: &AuthKey) -> Result<Option<Duration>, String> {
        self.record_failure_at(key, Instant::now())
    }

    fn record_failure_at(&self, key: &AuthKey, now: Instant) -> Result<Option<Duration>, String> {
        let mut state = self.lock()?;
        let entries = state.failures.entry(key.clone()).or_default();
        prune(entries, self.failure_window, now);
        entries.push_back(now);
        if entries.len() > self.max_failures {
            return Ok(Some(retry_after(entries, self.failure_window, now)));
        }
        Ok(None)
    }

    #[allow(dead_code)]
    pub fn reset(&self, key: &AuthKey) -> Result<(), String> {
        self.lock()?.failures.remove(key);
        Ok(())
    }
}

fn prune(entries: &mut VecDeque<Instant>, window: Duration, now: Instant) {
    while entries
        .front()
        .is_some_and(|timestamp| now.saturating_duration_since(*timestamp) >= window)
    {
        entries.pop_front();
    }
}

fn retry_after(entries: &VecDeque<Instant>, window: Duration, now: Instant) -> Duration {
    let Some(oldest) = entries.front() else {
        return Duration::ZERO;
    };
    window.saturating_sub(now.saturating_duration_since(*oldest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn ip() -> IpAddr {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }

    #[test]
    fn bearer_failures_limit_and_recover() {
        let limiter = AuthLimiter::new(2, Duration::from_secs(60));
        let key = AuthKey::Ip(ip());
        let start = Instant::now();
        assert_eq!(limiter.record_failure_at(&key, start).unwrap(), None);
        assert_eq!(
            limiter
                .record_failure_at(&key, start + Duration::from_secs(1))
                .unwrap(),
            None
        );
        let retry = limiter
            .check_failure_at(&key, start + Duration::from_secs(2))
            .unwrap()
            .expect("failure bucket locked");
        assert!(retry > Duration::ZERO && retry <= Duration::from_secs(58));
        assert!(limiter
            .record_failure_at(&key, start + Duration::from_secs(2))
            .unwrap()
            .is_some());
        assert_eq!(
            limiter
                .check_failure_at(&key, start + Duration::from_secs(61))
                .unwrap(),
            None
        );
    }

    #[test]
    fn request_cap_is_per_ip() {
        let limiter = AuthLimiter::new(10, Duration::from_secs(60));
        let start = Instant::now();
        for _ in 0..REQUEST_LIMIT {
            assert_eq!(limiter.check_request_at(ip(), start).unwrap(), None);
        }
        assert!(limiter.check_request_at(ip(), start).unwrap().is_some());
        let other = IpAddr::V6(Ipv6Addr::LOCALHOST);
        assert_eq!(limiter.check_request_at(other, start).unwrap(), None);
    }

    #[test]
    fn login_key_mode_is_independent_and_resettable() {
        let limiter = AuthLimiter::new(1, Duration::from_secs(60));
        let now = Instant::now();
        let login = AuthKey::Login {
            ip: ip(),
            username: "alice".to_string(),
        };
        let bearer = AuthKey::Ip(ip());
        assert_eq!(limiter.record_failure_at(&login, now).unwrap(), None);
        assert!(limiter.check_failure_at(&login, now).unwrap().is_some());
        assert_eq!(limiter.check_failure_at(&bearer, now).unwrap(), None);
        limiter.reset(&login).unwrap();
        assert_eq!(limiter.check_failure_at(&login, now).unwrap(), None);
    }
}
