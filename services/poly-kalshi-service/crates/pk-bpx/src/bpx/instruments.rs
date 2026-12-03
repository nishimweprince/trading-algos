//! Instruments and grid rounding. Bids round down, asks round up, quantities
//! floor to the step; below the minimum there is no order at all.

use std::str::FromStr;

use rust_decimal::Decimal;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use serde::Serialize;

use super::types::MarketInfo;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum BookState {
    Open,
    Other(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct PriceBand {
    pub min_multiplier: f64,
    pub max_multiplier: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Instrument {
    pub symbol: String,
    pub base: String,
    pub quote: String,
    pub tick: Decimal,
    pub step: Decimal,
    pub min_qty: Decimal,
    pub max_qty: Option<Decimal>,
    pub min_price: Option<Decimal>,
    pub max_price: Option<Decimal>,
    pub state: BookState,
    pub price_band: Option<PriceBand>,
}

fn dec(s: &str) -> anyhow::Result<Decimal> {
    Decimal::from_str(s.trim())
        .or_else(|_| Decimal::from_scientific(s.trim()))
        .map_err(|e| anyhow::anyhow!("{s:?}: {e}"))
}

impl Instrument {
    pub fn from_market(m: &MarketInfo) -> anyhow::Result<Self> {
        let tick = dec(&m.tick)?;
        let step = dec(&m.step)?;
        anyhow::ensure!(
            tick > Decimal::ZERO && step > Decimal::ZERO,
            "{}: tick and step must be positive",
            m.symbol
        );
        let opt = |s: &Option<String>| s.as_deref().map(dec).transpose();
        Ok(Self {
            symbol: m.symbol.clone(),
            base: m.base.clone(),
            quote: m.quote.clone(),
            tick,
            step,
            min_qty: opt(&m.min_qty)?.unwrap_or(step),
            max_qty: opt(&m.max_qty)?,
            min_price: opt(&m.min_price)?,
            max_price: opt(&m.max_price)?,
            state: if m.state.eq_ignore_ascii_case("open") {
                BookState::Open
            } else {
                BookState::Other(m.state.clone())
            },
            price_band: m
                .min_multiplier
                .zip(m.max_multiplier)
                .map(|(min_multiplier, max_multiplier)| PriceBand { min_multiplier, max_multiplier }),
        })
    }

    /// A synthetic instrument (tests, replay without a markets file).
    pub fn synthetic(symbol: &str, tick: &str, step: &str, min_qty: &str) -> Self {
        let (base, quote) = symbol.split_once('_').unwrap_or((symbol, "USDC"));
        Self {
            symbol: symbol.into(),
            base: base.into(),
            quote: quote.into(),
            tick: dec(tick).expect("tick"),
            step: dec(step).expect("step"),
            min_qty: dec(min_qty).expect("min"),
            max_qty: None,
            min_price: None,
            max_price: None,
            state: BookState::Open,
            price_band: None,
        }
    }

    pub fn quotable(&self) -> bool {
        self.state == BookState::Open
    }

    pub fn tick_f(&self) -> f64 {
        self.tick.to_f64().unwrap_or(0.0)
    }

    /// The grid-relevant fields: a change means cancel and requote.
    pub fn grid(&self) -> (Decimal, Decimal, Decimal) {
        (self.tick, self.step, self.min_qty)
    }

    fn to_dec(x: f64) -> Option<Decimal> {
        if x.is_finite() && x > 0.0 { Decimal::from_f64(x) } else { None }
    }

    fn clamp_price(&self, p: Decimal) -> Option<Decimal> {
        if self.min_price.is_some_and(|m| p < m)
            || self.max_price.is_some_and(|m| p > m)
            || p <= Decimal::ZERO
        {
            None
        } else {
            Some(p)
        }
    }

    /// Floor to the tick (a bid never pays more than asked for).
    pub fn bid_px(&self, x: f64) -> Option<Decimal> {
        let d = Self::to_dec(x)?;
        self.clamp_price(((d / self.tick).floor() * self.tick).normalize())
    }

    /// Ceil to the tick.
    pub fn ask_px(&self, x: f64) -> Option<Decimal> {
        let d = Self::to_dec(x)?;
        self.clamp_price(((d / self.tick).ceil() * self.tick).normalize())
    }

    /// Floor to the step; `None` below the minimum quantity.
    pub fn qty(&self, x: f64) -> Option<Decimal> {
        let d = Self::to_dec(x)?;
        let mut q = ((d / self.step).floor() * self.step).normalize();
        if let Some(max) = self.max_qty {
            q = q.min(max);
        }
        (q >= self.min_qty && q > Decimal::ZERO).then_some(q)
    }

    /// Integer ticks of a price (book keys).
    pub fn ticks(&self, x: f64) -> i64 {
        (x / self.tick_f()).round() as i64
    }

    /// Inside the published price band around `reference`, if any.
    pub fn in_band(&self, px: f64, reference: f64) -> bool {
        self.price_band
            .is_none_or(|b| px >= reference * b.min_multiplier && px <= reference * b.max_multiplier)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn sol() -> Instrument {
        Instrument::synthetic("SOL_USDC", "0.01", "0.01", "0.01")
    }

    #[test]
    fn rounding_examples() {
        let i = sol();
        assert_eq!(i.bid_px(142.317).unwrap().to_string(), "142.31");
        assert_eq!(i.ask_px(142.311).unwrap().to_string(), "142.32");
        assert_eq!(i.ask_px(142.31).unwrap().to_string(), "142.31");
        assert_eq!(i.qty(1.759).unwrap().to_string(), "1.75");
        assert_eq!(i.qty(0.009), None);
        assert_eq!(i.bid_px(f64::NAN), None);
        let btc = Instrument::synthetic("BTC_USDC", "0.1", "0.00001", "0.00001");
        assert_eq!(btc.bid_px(97_123.47).unwrap().to_string(), "97123.4");
        assert_eq!(btc.qty(0.002574).unwrap().to_string(), "0.00257");
    }

    proptest! {
        #[test]
        fn bid_le_x_le_ask_and_on_grid(x in 0.01f64..200_000.0, tick_exp in 0u32..4) {
            let tick = ["1", "0.1", "0.01", "0.001"][tick_exp as usize];
            let i = Instrument::synthetic("X_USDC", tick, "0.001", "0.001");
            let b = i.bid_px(x).unwrap_or(Decimal::ZERO);
            let a = i.ask_px(x).unwrap();
            let xd = Decimal::from_f64(x).unwrap();
            prop_assert!(b <= xd && xd <= a);
            prop_assert_eq!((b / i.tick).fract(), Decimal::ZERO);
            prop_assert_eq!((a / i.tick).fract(), Decimal::ZERO);
        }

        #[test]
        fn qty_never_exceeds_input(x in 0.0f64..10_000.0) {
            let i = Instrument::synthetic("X_USDC", "0.01", "0.001", "0.01");
            if let Some(q) = i.qty(x) {
                prop_assert!(q <= Decimal::from_f64(x).unwrap());
                prop_assert!(q >= i.min_qty);
                prop_assert_eq!((q / i.step).fract(), Decimal::ZERO);
            }
        }
    }
}
