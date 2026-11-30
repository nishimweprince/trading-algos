use std::collections::{HashMap, VecDeque};

pub const SOL: u64 = 1_000_000_000;
const BPS: u128 = 10_000;
const FEE_SCALE: u128 = 100_000;

#[derive(Clone, Copy, Debug, Default)]
pub struct Book {
    pub quote: u64,
    pub base: u64,
    pub real_quote: u64,
    pub real_base: u64,
    pub pool: bool,
}

impl Book {
    pub fn fee(self, supply: u64) -> u128 {
        if !self.pool {
            return 1250;
        }
        let cap =
            u128::from(self.quote) * u128::from(supply) / u128::from(self.base) / u128::from(SOL);
        const TIERS: &[(u128, u128)] = &[
            (420, 1250),
            (1470, 1200),
            (2460, 1150),
            (3440, 1100),
            (4420, 1050),
            (9820, 1000),
            (14740, 950),
            (19650, 900),
            (24560, 850),
            (29460, 800),
            (34380, 750),
            (39300, 700),
            (44210, 650),
            (49120, 600),
            (54030, 550),
            (58940, 525),
            (63860, 500),
            (68770, 475),
            (73681, 450),
            (78590, 425),
            (83500, 400),
            (88400, 375),
            (93330, 350),
            (98240, 325),
        ];
        TIERS
            .iter()
            .find(|(upper, _)| cap < *upper)
            .map_or(300, |(_, fee)| *fee)
    }

    pub fn buy(self, budget: u64, impact_bps: u64, supply: u64) -> Option<(u64, u64)> {
        let q = u128::from(self.quote);
        let b = u128::from(self.base);
        let fee = self.fee(supply);
        let mut lo = 0;
        let mut hi = u128::from(budget) * FEE_SCALE / (FEE_SCALE + fee);
        let output = |x| b * x / (q + x);
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let out = output(mid);
            // Continuous average impact is x/q. Base-inventory constraints are checked separately.
            if mid * BPS <= q * u128::from(impact_bps) && out <= u128::from(self.real_base) {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let out = output(lo);
        if out == 0 || lo * b * BPS > out * q * (BPS + u128::from(impact_bps)) {
            return None;
        }
        Some(((lo + (lo * fee).div_ceil(FEE_SCALE)) as u64, out as u64))
    }

    pub fn sell(self, qty: u64, supply: u64) -> Option<u64> {
        let gross =
            u128::from(self.quote) * u128::from(qty) / (u128::from(self.base) + u128::from(qty));
        if gross > u128::from(self.real_quote) {
            return None;
        }
        Some((gross - (gross * self.fee(supply)).div_ceil(FEE_SCALE)) as u64)
    }
}

pub struct Window {
    seconds: u64,
    events: VecDeque<(u64, i64, u32)>,
    buyers: HashMap<u32, u32>,
    pub net: i64,
}

impl Window {
    pub fn new(seconds: u64) -> Self {
        Self {
            seconds,
            events: VecDeque::new(),
            buyers: HashMap::new(),
            net: 0,
        }
    }
    pub fn advance(&mut self, now: u64) {
        while self
            .events
            .front()
            .is_some_and(|(ts, _, _)| now - ts > self.seconds)
        {
            let (_, signed, wallet) = self.events.pop_front().unwrap();
            self.net -= signed;
            if signed > 0 {
                let count = self.buyers.get_mut(&wallet).unwrap();
                *count -= 1;
                if *count == 0 {
                    self.buyers.remove(&wallet);
                }
            }
        }
    }
    pub fn push(&mut self, ts: u64, signed: i64, wallet: u32) {
        self.events.push_back((ts, signed, wallet));
        self.net += signed;
        if signed > 0 {
            *self.buyers.entry(wallet).or_default() += 1;
        }
    }
    pub fn sells(&self) -> u64 {
        self.events
            .iter()
            .filter(|(_, signed, _)| *signed < 0)
            .map(|(_, signed, _)| signed.unsigned_abs())
            .sum()
    }

    pub fn breadth(&self) -> usize {
        self.buyers.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buy_respects_price_impact_budget_and_real_inventory() {
        let book = Book {
            quote: 100 * SOL,
            base: 200_000_000_000_000,
            real_quote: 70 * SOL,
            real_base: 2_000_000_000_000,
            pool: false,
        };
        let (paid, qty) = book.buy(2 * SOL, 150, 10_u64.pow(15)).unwrap();
        assert!(paid <= 2 * SOL);
        assert!(qty <= book.real_base);
        assert!(book.sell(qty, 10_u64.pow(15)).unwrap() < paid);
        assert!(
            Book {
                real_base: 0,
                ..book
            }
            .buy(SOL, 150, 10_u64.pow(15))
            .is_none()
        );
    }

    #[test]
    fn flow_window_expires_wallet_only_after_its_last_buy_ages_out() {
        let mut flow = Window::new(30);
        flow.push(100, 2, 5);
        flow.push(115, 3, 5);
        flow.push(118, -1, 5);
        flow.advance(131);
        assert_eq!((flow.net, flow.breadth()), (2, 1));
        flow.advance(146);
        assert_eq!((flow.net, flow.breadth()), (-1, 0));
        flow.advance(149);
        assert_eq!((flow.net, flow.breadth()), (0, 0));
    }
}
