//! A ladder's size distribution and the exact split of its quantity over
//! its levels, as the Triggers API rounds it.

use std::cmp::Ordering;

use crate::errors::{Error, Result};
use crate::types::{Price, Quantity};

/// Fewest and most levels a ladder takes: 2 to 100 orders.
pub(crate) const LADDER_LEVELS_MIN: usize = 2;
pub(crate) const LADDER_LEVELS_MAX: usize = 100;
/// The basis points of a whole: 10000 is 100 percent.
const BPS_WHOLE: u32 = 10_000;
/// The exponential ratios the contract takes, in basis points, 10000 left out.
const RATIO_BPS_MIN: u32 = 1_000;
const RATIO_BPS_MAX: u32 = 100_000;

/// How a ladder splits its quantity over its levels, which run from the
/// lowest price to the highest on both sides.
///
/// Each variant is one `LadderDistribution` of the contract. Only
/// [`Self::Exponential`] takes a ratio and only [`Self::Custom`] takes
/// weights, so a create cannot send a ratio or weights the distribution
/// does not use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LadderSizeDistribution {
    /// Equal weights.
    Even,
    /// Weights 1 through N, from the lowest price to the highest.
    LinearIncreasing,
    /// Weights N through 1, from the lowest price to the highest.
    LinearDecreasing,
    /// Each level weighs the previous one times `ratio_bps / 10000`. The
    /// ratio is 1000 to 100000 basis points, 10000 excluded (use
    /// [`Self::Even`] for equal weights).
    Exponential { ratio_bps: u32 },
    /// One positive weight per level, in basis points, from the lowest
    /// price to the highest, totaling 10000 (100 percent).
    Custom { weights_bps: Vec<u32> },
}

impl LadderSizeDistribution {
    /// The level weights, from the lowest price to the highest, exactly.
    fn weights(&self, levels: usize) -> Result<Vec<Natural>> {
        if !(LADDER_LEVELS_MIN..=LADDER_LEVELS_MAX).contains(&levels) {
            return Err(Error::validation(format!(
                "a ladder has {LADDER_LEVELS_MIN} to {LADDER_LEVELS_MAX} levels, not {levels}"
            )));
        }
        let small = |w: u64| Natural::from_u64(w);
        Ok(match self {
            Self::Even => (0..levels).map(|_| small(1)).collect(),
            Self::LinearIncreasing => (1..=levels as u64).map(small).collect(),
            Self::LinearDecreasing => (1..=levels as u64).rev().map(small).collect(),
            Self::Exponential { ratio_bps } => {
                check_ratio_bps(*ratio_bps)?;
                // ratio^i * 10000^(N-1-i): the weights times 10000^(N-1),
                // so each is an integer and their proportions are exact.
                (0..levels)
                    .map(|i| {
                        let mut w = small(1);
                        for _ in 0..i {
                            w = w.mul_u64(u64::from(*ratio_bps));
                        }
                        for _ in 0..(levels - 1 - i) {
                            w = w.mul_u64(u64::from(BPS_WHOLE));
                        }
                        w
                    })
                    .collect()
            }
            Self::Custom { weights_bps } => {
                check_weights_bps(weights_bps, levels)?;
                weights_bps.iter().map(|w| small(u64::from(*w))).collect()
            }
        })
    }

    /// Splits `total_lots` whole lots over `levels` levels the way the
    /// Triggers API does, from the lowest price to the highest.
    ///
    /// Each level gets `total_lots * weight / sum of weights` lots, floored.
    /// The lots left over go one each to the levels with the largest
    /// remainders, the higher price first on a tie. The arithmetic is exact
    /// at any size, exponential weights included. A lot is the pair's
    /// `step_size`: see [`crate::catalogs::Manager::preview_ladder`] for the
    /// split of a create's quantity, with its prices and the market's
    /// minimums checked.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] when `levels` is outside 2 to 100, an
    /// exponential ratio is outside 1000 to 100000 or is 10000, or custom
    /// weights are not one positive weight per level totaling 10000.
    ///
    /// # Example
    ///
    /// ```
    /// use polyester::models::LadderSizeDistribution;
    ///
    /// // Eight lots over three even levels: the higher prices take the extra lots.
    /// assert_eq!(LadderSizeDistribution::Even.split_lots(8, 3)?, vec![2, 3, 3]);
    /// let doubling = LadderSizeDistribution::Exponential { ratio_bps: 20_000 };
    /// assert_eq!(doubling.split_lots(14, 3)?, vec![2, 4, 8]);
    /// # Ok::<(), polyester::Error>(())
    /// ```
    pub fn split_lots(&self, total_lots: u64, levels: usize) -> Result<Vec<u64>> {
        let weights = self.weights(levels)?;
        let sum = weights.iter().fold(Natural::zero(), |acc, w| acc.add(w));
        let total = Natural::from_u64(total_lots);
        let mut lots = Vec::with_capacity(levels);
        let mut remainders = Vec::with_capacity(levels);
        for weight in &weights {
            let share = weight.mul_natural(&total);
            // The share is at most `total_lots` times the sum.
            let (quotient, remainder) = share.div_rem_bounded(&sum, total_lots);
            lots.push(quotient);
            remainders.push(remainder);
        }
        let mut left = total_lots - lots.iter().sum::<u64>();
        let mut order: Vec<usize> = (0..levels).collect();
        // Largest remainder first. On a tie, the higher level (price) first.
        order.sort_by(|&a, &b| remainders[b].cmp(&remainders[a]).then(b.cmp(&a)));
        for i in order {
            if left == 0 {
                break;
            }
            lots[i] += 1;
            left -= 1;
        }
        Ok(lots)
    }
}

/// An exponential ratio the contract takes.
pub(crate) fn check_ratio_bps(ratio_bps: u32) -> Result<()> {
    if !(RATIO_BPS_MIN..=RATIO_BPS_MAX).contains(&ratio_bps) || ratio_bps == BPS_WHOLE {
        return Err(Error::validation(format!(
            "ladder ratio_bps must be {RATIO_BPS_MIN} to {RATIO_BPS_MAX} excluding {BPS_WHOLE}, not {ratio_bps}"
        )));
    }
    Ok(())
}

/// Custom weights the contract takes: one positive weight per level,
/// totaling 10000 basis points.
pub(crate) fn check_weights_bps(weights_bps: &[u32], levels: usize) -> Result<()> {
    if weights_bps.len() != levels {
        return Err(Error::validation(format!(
            "ladder weights_bps needs one weight per level: {} weights for {levels} levels",
            weights_bps.len()
        )));
    }
    if let Some(i) = weights_bps.iter().position(|w| *w == 0 || *w > BPS_WHOLE) {
        return Err(Error::validation(format!(
            "ladder weights_bps[{i}] must be 1 to {BPS_WHOLE}, not {}",
            weights_bps[i]
        )));
    }
    let sum: u64 = weights_bps.iter().map(|w| u64::from(*w)).sum();
    if sum != u64::from(BPS_WHOLE) {
        return Err(Error::validation(format!(
            "ladder weights_bps must total {BPS_WHOLE}, not {sum}"
        )));
    }
    Ok(())
}

/// One level of a ladder preview: its price and its quantity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LadderLevel {
    /// The level's limit price.
    pub price: Price,
    /// The level's base quantity, a whole number of the pair's steps.
    pub qty: Quantity,
}

/// A non-negative integer of any size, little-endian in base 2^32. Only
/// what the ladder split and its minimum checks need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Natural {
    limbs: Vec<u32>,
}

impl Natural {
    pub(crate) fn zero() -> Self {
        Self { limbs: Vec::new() }
    }

    pub(crate) fn from_u64(value: u64) -> Self {
        let mut n = Self {
            limbs: vec![value as u32, (value >> 32) as u32],
        };
        n.trim();
        n
    }

    /// The value of ASCII decimal `digits`, leading zeros allowed.
    pub(crate) fn from_digits(digits: &str) -> Self {
        digits.bytes().fold(Self::zero(), |acc, d| {
            acc.mul_u64(10).add(&Self::from_u64(u64::from(d - b'0')))
        })
    }

    /// `self * 10^exp`.
    pub(crate) fn mul_pow10(&self, exp: usize) -> Self {
        (0..exp).fold(self.clone(), |acc, _| acc.mul_u64(10))
    }

    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    pub(crate) fn mul_u64(&self, factor: u64) -> Self {
        self.mul_natural(&Self::from_u64(factor))
    }

    pub(crate) fn mul_natural(&self, other: &Self) -> Self {
        let mut limbs = vec![0u32; self.limbs.len() + other.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &b) in other.limbs.iter().enumerate() {
                let cur = u64::from(limbs[i + j]) + u64::from(a) * u64::from(b) + carry;
                limbs[i + j] = cur as u32;
                carry = cur >> 32;
            }
            let mut k = i + other.limbs.len();
            while carry != 0 {
                let cur = u64::from(limbs[k]) + carry;
                limbs[k] = cur as u32;
                carry = cur >> 32;
                k += 1;
            }
        }
        let mut n = Self { limbs };
        n.trim();
        n
    }

    pub(crate) fn add(&self, other: &Self) -> Self {
        let len = self.limbs.len().max(other.limbs.len());
        let mut limbs = Vec::with_capacity(len + 1);
        let mut carry = 0u64;
        for i in 0..len {
            let a = u64::from(self.limbs.get(i).copied().unwrap_or(0));
            let b = u64::from(other.limbs.get(i).copied().unwrap_or(0));
            let cur = a + b + carry;
            limbs.push(cur as u32);
            carry = cur >> 32;
        }
        limbs.push(carry as u32);
        let mut n = Self { limbs };
        n.trim();
        n
    }

    /// `self - other`. `other` must not be larger.
    fn sub(&self, other: &Self) -> Self {
        let mut limbs = Vec::with_capacity(self.limbs.len());
        let mut borrow = 0i64;
        for i in 0..self.limbs.len() {
            let a = i64::from(self.limbs[i]);
            let b = i64::from(other.limbs.get(i).copied().unwrap_or(0));
            let mut cur = a - b - borrow;
            borrow = 0;
            if cur < 0 {
                cur += 1 << 32;
                borrow = 1;
            }
            limbs.push(cur as u32);
        }
        debug_assert_eq!(borrow, 0, "subtrahend larger than minuend");
        let mut n = Self { limbs };
        n.trim();
        n
    }

    /// `(self / divisor, self % divisor)` for a quotient known to be at
    /// most `bound`, found by bisection. `divisor` must not be zero.
    fn div_rem_bounded(&self, divisor: &Self, bound: u64) -> (u64, Self) {
        let (mut lo, mut hi) = (0u64, bound);
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if divisor.mul_u64(mid) <= *self {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        (lo, self.sub(&divisor.mul_u64(lo)))
    }
}

impl Ord for Natural {
    fn cmp(&self, other: &Self) -> Ordering {
        self.limbs
            .len()
            .cmp(&other.limbs.len())
            .then_with(|| self.limbs.iter().rev().cmp(other.limbs.iter().rev()))
    }
}

impl PartialOrd for Natural {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn even_split_gives_the_extra_lots_to_the_higher_prices() {
        // The contract's own example: 8 lots over 3 levels give 2, 3, 3.
        assert_eq!(
            LadderSizeDistribution::Even.split_lots(8, 3).unwrap(),
            vec![2, 3, 3]
        );
        assert_eq!(
            LadderSizeDistribution::Even.split_lots(9, 3).unwrap(),
            vec![3, 3, 3]
        );
        assert_eq!(
            LadderSizeDistribution::Even.split_lots(1, 3).unwrap(),
            vec![0, 0, 1]
        );
    }

    #[test]
    fn linear_weights_run_from_the_lowest_price() {
        // Weights 1, 2, 3 over 12 lots: exactly 2, 4, 6.
        let up = LadderSizeDistribution::LinearIncreasing;
        assert_eq!(up.split_lots(12, 3).unwrap(), vec![2, 4, 6]);
        let down = LadderSizeDistribution::LinearDecreasing;
        assert_eq!(down.split_lots(12, 3).unwrap(), vec![6, 4, 2]);
        // 10 lots by 1, 2, 3: 1.67, 3.33, 5 floor to 1, 3, 5, and the largest
        // remainder (2/3, the lowest level) takes the extra lot.
        assert_eq!(up.split_lots(10, 3).unwrap(), vec![2, 3, 5]);
    }

    #[test]
    fn largest_remainder_wins_before_the_price_tie_break() {
        // Weights 3000, 3000, 4000 over 7 lots: 2.1, 2.1, 2.8 -> 2, 2, 2,
        // and the one extra lot goes to the largest remainder.
        let custom = LadderSizeDistribution::Custom {
            weights_bps: vec![3_000, 3_000, 4_000],
        };
        assert_eq!(custom.split_lots(7, 3).unwrap(), vec![2, 2, 3]);
        // Weights 4000, 3000, 3000 over 7 lots: 2.8, 2.1, 2.1 -> 3, 2, 2.
        let custom = LadderSizeDistribution::Custom {
            weights_bps: vec![4_000, 3_000, 3_000],
        };
        assert_eq!(custom.split_lots(7, 3).unwrap(), vec![3, 2, 2]);
    }

    #[test]
    fn exponential_weights_are_exact_at_any_size() {
        let halving = LadderSizeDistribution::Exponential { ratio_bps: 5_000 };
        assert_eq!(halving.split_lots(7, 3).unwrap(), vec![4, 2, 1]);
        // 100 levels at the largest ratio: weights up to 10^500, past any
        // fixed-width integer. The lots still add up, and the top level
        // takes nearly everything.
        let steep = LadderSizeDistribution::Exponential { ratio_bps: 100_000 };
        let lots = steep.split_lots(u64::MAX / 2, 100).unwrap();
        assert_eq!(lots.iter().sum::<u64>(), u64::MAX / 2);
        assert!(lots[99] > lots[98] && lots[98] > lots[97]);
        assert!(lots.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn refuses_what_the_contract_refuses() {
        let even = LadderSizeDistribution::Even;
        assert!(even.split_lots(10, 1).is_err());
        assert!(even.split_lots(10, 101).is_err());
        for ratio_bps in [999, 10_000, 100_001] {
            let exp = LadderSizeDistribution::Exponential { ratio_bps };
            assert!(exp.split_lots(10, 3).is_err(), "{ratio_bps}");
        }
        for weights_bps in [
            vec![5_000, 5_000],
            vec![5_000, 5_000, 0],
            vec![3_000, 3_000, 3_000],
        ] {
            let custom = LadderSizeDistribution::Custom { weights_bps };
            assert!(custom.split_lots(10, 3).is_err());
        }
    }

    #[test]
    fn natural_arithmetic_round_trips() {
        let a = Natural::from_u64(u64::MAX)
            .mul_u64(u64::MAX)
            .add(&Natural::from_u64(7));
        let b = Natural::from_u64(u64::MAX);
        let (q, r) = a.div_rem_bounded(&b, u64::MAX);
        assert_eq!(q, u64::MAX);
        assert_eq!(r, Natural::from_u64(7));
        assert!(Natural::zero() < Natural::from_u64(1));
        assert_eq!(Natural::from_u64(0), Natural::zero());
    }
}
