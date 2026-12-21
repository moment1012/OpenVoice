//! A manual limit budgets encoded video across all requested tiers. Audio,
//! transport headers and repair packets are separate from encoder targets.
use voice_server::screen::{layer_rate, CAPS};

pub const LIMITS: &[u8] = &[0, 2, 3, 4, 6, 8, 10, 12, 16, 20];

pub fn label(mbps: u8) -> String {
    if mbps == 0 {
        "自动".into()
    } else {
        format!("{mbps} Mbps")
    }
}

pub fn targets(mask: u8, source: u32, mbps: u8) -> [u32; CAPS.len()] {
    let mut rates = std::array::from_fn(|i| {
        if mask & (1 << i) == 0 {
            0
        } else {
            layer_rate(i, source)
        }
    });
    let total: u32 = rates.iter().sum();
    let max = voice_server::screen::MAX_VIDEO_KBPS;
    let budget = if mbps == 0 {
        max
    } else {
        (u32::from(mbps) * 1000).min(max)
    };
    if total > budget {
        // Retain the relay's minimum where possible, then share the rest
        // proportionally. Rounding down cannot overcommit the budget.
        let count = rates.iter().filter(|&&v| v != 0).count() as u32;
        let floor = 400.min(budget / count).min(source);
        let reserved = floor * count;
        for rate in rates.iter_mut().filter(|v| **v != 0) {
            *rate = floor
                + (u64::from(*rate - floor) * u64::from(budget - reserved)
                    / u64::from(total - reserved)) as u32;
        }
    }
    rates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_viewer_combinations_fit_the_shared_limit() {
        for source in [400, 1250, 4000, 12000, 50000] {
            for mask in 0..32 {
                for &mbps in LIMITS.iter().chain(&[20, 30, 40, 50]) {
                    let rates = targets(mask, source, mbps);
                    let total: u32 = rates.iter().sum();
                    let auto: [u32; 5] = std::array::from_fn(|i| {
                        if mask & (1 << i) == 0 {
                            0
                        } else {
                            layer_rate(i, source)
                        }
                    });
                    let expected = auto.iter().sum::<u32>().min(if mbps == 0 {
                        20_000
                    } else {
                        (u32::from(mbps) * 1000).min(20_000)
                    });
                    assert!((total..total + 5).contains(&expected));
                    for (i, &rate) in rates.iter().enumerate() {
                        if mask & (1 << i) == 0 {
                            assert_eq!(rate, 0);
                        } else {
                            assert!((400..=layer_rate(i, source)).contains(&rate));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn leaving_a_tier_restores_capacity_without_overriding_server() {
        assert_eq!(targets(17, 12000, 0), [12000, 0, 0, 0, 4000]);
        assert_eq!(targets(1, 12000, 8), [8000, 0, 0, 0, 0]);
        assert_eq!(targets(1, 3000, 8), [3000, 0, 0, 0, 0]);
        assert_eq!(targets(16, 50000, 20), [0, 0, 0, 0, 4000]);
        assert_eq!(targets(1, 50000, 0)[0], 20000);
        assert_eq!(targets(1, 50000, 50)[0], 20000);
        assert_eq!(label(0), "自动");
        assert_eq!(label(4), "4 Mbps");
    }
}
