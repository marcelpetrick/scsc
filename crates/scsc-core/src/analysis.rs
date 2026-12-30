// SPDX-License-Identifier: GPL-3.0-or-later
//! Filtering, statistics and verdicts over measurements.
//!
//! All functions are pure. Checks are expected oldest first, as the API returns them.
//! A missing value is left out, never counted as zero. Checks made while the computer was
//! busy are left out of speed medians and verdicts, because they say little about the line.
//! Only the search for factors of jitter keeps them: there the load is one of the questions.

mod buckets;
mod connection;
mod factors;
mod filter;
mod hours;
mod jitter;
#[cfg(test)]
mod real_life_tests;
mod servers;
mod stats;
#[cfg(test)]
mod tests;
mod verdict;

pub use buckets::{Bucket, bucket_width_ms, by_hour, by_weekday_hour, time_buckets};
pub use connection::{
    Connection, Pair, Period, References, Usual, connections, connections_of_part, known_wifis,
    like_with_like,
};
pub use factors::{Factor, FactorReport, FactorResult, Side, holm, jitter_factors, spearman};
pub use filter::{Band, Filter, Metric};
pub use hours::{MIN_EARLIER, MIN_EARLIER_DAYS, Missing, Need};
pub use jitter::{
    BloatGrade, BloatPlace, Bufferbloat, HIGH_LOSS_PCT, LossPlace, MainOrigin, Origin,
    OriginShares, OutageSummary, Path, Place, bufferbloat, jitter_origins, loss_place,
    outage_length_ms, outage_summary, pulse_origins,
};
pub use servers::{
    MIN_SERVER_CHECKS, ServerReport, ServerStat, ServerVerdict, by_server, by_server_of_part,
};
pub use stats::{
    Spread, chi_square_tail, kruskal_wallis, mean, median, percentile, weighted_median,
};
pub use verdict::{
    Change, ContractUse, Counts, DayReport, LastDay, MIN_CHECKS, PhaseSummary, Reference,
    ReferenceKind, Settings, Share, SlowHours, SlowPeriod, TooEarly, Trend, change,
    change_or_missing, day_report, earlier_from, is_slow, last_day, summarize,
};
