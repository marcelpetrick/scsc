// SPDX-License-Identifier: GPL-3.0-or-later
//! Small statistics. `None` when there are too few values for an honest answer.

use std::time::Duration;

pub fn mbps(bytes: u64, time: Duration) -> f64 {
    bytes as f64 * 8.0 / 1e6 / time.as_secs_f64().max(1e-6)
}

pub fn median(values: &[f64]) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    let upper = *sorted.get(middle)?;
    let even = sorted.len().is_multiple_of(2);
    Some(if even {
        (sorted[middle - 1] + upper) / 2.0
    } else {
        upper
    })
}

/// Needs three values: the spread of one or two says nothing.
pub fn standard_deviation(values: &[f64]) -> Option<f64> {
    if values.len() < 3 {
        return None;
    }
    let count = values.len() as f64;
    let mean = values.iter().sum::<f64>() / count;
    Some((values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / count).sqrt())
}

/// A number from outside. "nan" and "inf" would spoil every calculation and the database.
pub fn parse(text: &str) -> Option<f64> {
    text.parse().ok().filter(|v: &f64| v.is_finite())
}

/// Mean absolute difference of consecutive values.
pub fn mean_step(values: &[f64]) -> Option<f64> {
    let steps: Vec<f64> = values.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
    (!steps.is_empty()).then(|| steps.iter().sum::<f64>() / steps.len() as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_numbers() {
        assert_eq!(mbps(1_250_000, Duration::from_secs(2)), 5.0);
        assert_eq!(median(&[9.0, 1.0, 5.0]), Some(5.0));
        assert_eq!(median(&[4.0, 1.0, 2.0, 9.0]), Some(3.0));
        assert_eq!(
            standard_deviation(&[2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0]),
            Some(2.0)
        );
        assert_eq!(mean_step(&[10.0, 12.0, 11.0]), Some(1.5));
    }

    #[test]
    fn only_real_numbers() {
        assert_eq!(parse("-1.5"), Some(-1.5));
        for text in ["nan", "inf", "-infinity", "1e999", "", "x"] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn too_few_values() {
        assert_eq!(median(&[]), None);
        assert_eq!(standard_deviation(&[1.0, 2.0]), None);
        assert_eq!(mean_step(&[1.0]), None);
    }
}
