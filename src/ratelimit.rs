use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Sliding-window rate limiter in-memory, per IP.
pub struct RateLimiter {
    max: usize,
    window: Duration,
    hits: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
}

impl RateLimiter {
    pub fn new(max: usize, window: Duration) -> Self {
        Self { max, window, hits: Mutex::new(HashMap::new()) }
    }

    pub fn max(&self) -> usize {
        self.max
    }

    /// Ok(sisa kuota) atau Err(detik sampai boleh coba lagi).
    pub fn check(&self, ip: IpAddr) -> Result<usize, u64> {
        let now = Instant::now();
        let mut map = self.hits.lock().unwrap();
        let q = map.entry(ip).or_default();
        while let Some(&t) = q.front() {
            if now.duration_since(t) >= self.window {
                q.pop_front();
            } else {
                break;
            }
        }
        if q.len() >= self.max {
            let oldest = *q.front().unwrap();
            let wait = self.window.saturating_sub(now.duration_since(oldest));
            return Err(wait.as_secs() + 1);
        }
        q.push_back(now);
        Ok(self.max - q.len())
    }

    /// Buang entry kadaluarsa supaya memori tidak membengkak.
    pub fn gc(&self) {
        let now = Instant::now();
        let mut map = self.hits.lock().unwrap();
        map.retain(|_, q| {
            while let Some(&t) = q.front() {
                if now.duration_since(t) >= self.window {
                    q.pop_front();
                } else {
                    break;
                }
            }
            !q.is_empty()
        });
    }
}
