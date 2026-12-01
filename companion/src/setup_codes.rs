use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(60);
const MAX_ATTEMPTS: u8 = 5;

struct Window {
    code: String,
    expires: Instant,
    attempts: u8,
    used: bool,
}

pub struct Attempt {
    pub code: String,
    expires: Instant,
}

#[derive(Default)]
pub struct SetupCodes {
    shown: Option<Window>,
}

fn generate() -> Result<String, String> {
    // Rejection sampling gives every six-digit string the same probability.
    const COUNT: u32 = 1_000_000;
    let limit = u32::MAX - u32::MAX % COUNT;
    loop {
        let mut bytes = [0; 4];
        getrandom::getrandom(&mut bytes).map_err(|_| "Could not generate a setup code.")?;
        let number = u32::from_le_bytes(bytes);
        if number < limit {
            return Ok(format!("{:06}", number % COUNT));
        }
    }
}

impl SetupCodes {
    // Only a local display/copy issues a code. Network traffic cannot create a new window.
    pub fn display(&mut self, now: Instant) -> Result<(Option<String>, u64), String> {
        if self.shown.as_ref().is_none_or(|w| now >= w.expires) {
            let mut code = generate()?;
            while self.shown.as_ref().is_some_and(|last| last.code == code) {
                code = generate()?;
            }
            self.shown = Some(Window {
                code,
                expires: now + LIFETIME,
                attempts: 0,
                used: false,
            });
        }
        let window = self.shown.as_ref().expect("display issued a code");
        let remaining = window.expires.duration_since(now);
        let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0);
        let available = !window.used && window.attempts < MAX_ATTEMPTS;
        Ok((available.then(|| window.code.clone()), seconds))
    }

    // Charge even malformed or abandoned handshakes; share the budget across all peers.
    pub fn begin(&mut self, now: Instant) -> Option<Attempt> {
        let window = self.shown.as_mut()?;
        if now >= window.expires || window.used || window.attempts >= MAX_ATTEMPTS {
            return None;
        }
        window.attempts += 1;
        Some(Attempt {
            code: window.code.clone(),
            expires: window.expires,
        })
    }

    pub fn consume(&mut self, attempt: &Attempt, now: Instant) -> bool {
        let Some(window) = &mut self.shown else {
            return false;
        };
        if window.used || window.expires != attempt.expires || now >= window.expires {
            return false;
        }
        window.used = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_applies_to_in_flight_attempts_and_copy_does_not_extend_it() {
        let now = Instant::now();
        let mut codes = SetupCodes::default();
        assert!(codes.begin(now).is_none());
        let (first, seconds) = codes.display(now).unwrap();
        assert_eq!(seconds, 60);
        let first = first.unwrap();
        assert_eq!(first.len(), 6);
        assert!(first.bytes().all(|b| b.is_ascii_digit()));
        let attempt = codes.begin(now).unwrap();
        assert_eq!(
            codes
                .display(now + LIFETIME - Duration::from_millis(100))
                .unwrap(),
            (Some(first.clone()), 1)
        );
        let later = now + LIFETIME;
        assert!(!codes.consume(&attempt, later));
        assert!(codes.begin(later).is_none());
        assert_ne!(codes.display(later).unwrap().0.unwrap(), first);
        assert!(!codes.consume(&attempt, later));
    }

    #[test]
    fn one_redemption_and_one_shared_attempt_budget_per_window() {
        let now = Instant::now();
        let mut codes = SetupCodes::default();
        codes.display(now).unwrap();
        let tickets: Vec<_> = (0..MAX_ATTEMPTS)
            .map(|_| codes.begin(now).unwrap())
            .collect();
        assert!(codes.begin(now).is_none());
        assert!(codes.display(now).unwrap().0.is_none());
        assert!(codes.consume(&tickets[0], now));
        assert!(!codes.consume(&tickets[1], now));
        let later = now + LIFETIME;
        codes.display(later).unwrap();
        let fresh = codes.begin(later).unwrap();
        assert!(codes.consume(&fresh, later));
        assert!(codes.begin(later).is_none());
        assert!(codes.display(later).unwrap().0.is_none());
    }
}
