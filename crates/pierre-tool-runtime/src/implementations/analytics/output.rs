// ABOUTME: The shapes the analytics tools answer with, and the schemas derived from them
// ABOUTME: One module for the family so a client can see every analytics contract in one place
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Result types for the analytics tools.
//!
//! The payloads these describe were built with `json!` inside the handler
//! modules, which is why they could not declare an `outputSchema`: a literal
//! has no type to derive one from. They are platform-owned shapes — the
//! numbers come from `dravr_cageux`, but the projection is ours — so typing
//! them needs nothing from the science crate.
//!
//! Several of these tools answer with genuinely different shapes depending on
//! what the athlete asked for or what the data supported. Those are untagged
//! enums, one variant per shape, so the derived schema is an `anyOf` a client
//! can actually branch on rather than a union of every field anything might
//! send. Every variant carries a required field no other variant has, which
//! is what makes the arms distinguishable in practice — schemars emits
//! `anyOf` for an untagged enum, so the schema does not assert that for you.

use dravr_cageux::form_reading::FormInterpretation;
use dravr_cageux::zones::HeartRateReading;
use pierre_core::models::provider_context::ProviderActivityContext;
use pierre_core::models::FormBand;
use pierre_fitness_compute::weather::WeatherDifficulty;
use serde::{Deserialize, Serialize};

// ----------------------------------------------------------------------------
// analyze_performance_trends
// ----------------------------------------------------------------------------

/// What `analyze_performance_trends` answers with.
///
/// One shape covers all seven of the handler's returns. Six of them are
/// degenerate — no activities, an unknown metric, too few points to regress,
/// a regression that failed — and differ from the real answer only in
/// carrying no `statistics`. Making that one field optional says exactly
/// that, where seven variants would have said it six times.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct PerformanceTrendsResult {
    /// The metric requested, echoed back.
    pub metric: String,
    /// The window requested, echoed back: week, month, quarter or year.
    pub timeframe: String,
    /// `improving`, `stable` or `declining` when the regression ran; otherwise
    /// why it did not — `no_data`, `invalid_metric`, `needs_more_data`,
    /// `insufficient_data` or `calculation_error`.
    pub trend: String,
    /// How many activities the answer is based on.
    pub activities_analyzed: usize,
    /// The regression itself. Absent when `trend` reports why there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statistics: Option<TrendStatistics>,
    /// Plain-language readings of the trend, always at least one.
    pub insights: Vec<String>,
}

/// The linear regression behind a performance trend.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct TrendStatistics {
    /// Change in the metric from one activity to the next, fitted over the
    /// activities in date order. Not per day: activities are not evenly
    /// spaced, and the fit reads each one as one step.
    pub slope: f64,
    /// Share of variance the line explains, 0 to 1. How well the line fits,
    /// not a confidence level: `p_value` carries the slope's significance.
    pub r_squared: f64,
    /// Pearson correlation between the metric and time.
    pub correlation: f64,
    /// Standard error of the slope estimate.
    pub standard_error: f64,
    /// Significance of the slope. Absent when the regression could not
    /// produce one — too few points for the t-distribution to be defined.
    pub p_value: Option<f64>,
    /// Mean of every point in the window, for comparison against the fit.
    pub moving_average_7day: f64,
    /// First value in the window; absent when the window was empty.
    pub start_value: Option<f64>,
    /// Last value in the window; absent when the window was empty.
    pub end_value: Option<f64>,
    /// Change from first to last as a percentage. Absent when there are fewer
    /// than two points, or the first value was zero and the ratio undefined.
    pub percent_change: Option<f64>,
}

// ----------------------------------------------------------------------------
// detect_patterns
// ----------------------------------------------------------------------------

/// What `detect_patterns` answers with.
///
/// The tool takes a `pattern_type` and each detector reports something
/// different — a weekly schedule has training days, an overtraining check has
/// risk and warning signs — so this is genuinely five shapes rather than one
/// with many optional fields. Every variant carries a required field no other
/// variant has, so exactly one arm of the derived `anyOf` accepts any given
/// answer — `every_detect_patterns_shape_matches_exactly_one_arm` checks
/// that arm by arm, because `anyOf` alone would tolerate an overlap.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum PatternsResult {
    /// Fewer than three activities: nothing to detect from.
    Insufficient(InsufficientPatternData),
    /// Which days of the week the athlete trains on.
    WeeklySchedule(Box<WeeklySchedulePatternResult>),
    /// Whether hard and easy days alternate.
    HardEasy(Box<HardEasyPatternResult>),
    /// Whether weekly volume is climbing, and whether it spiked.
    VolumeProgression(Box<VolumeProgressionResult>),
    /// Warning signs of accumulated fatigue.
    Overtraining(Box<OvertrainingResult>),
}

/// The answer when there is not enough history to detect anything.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct InsufficientPatternData {
    /// The pattern type requested, echoed back.
    pub pattern_type: String,
    /// How many activities were available. Fewer than three.
    pub activities_analyzed: usize,
    /// Empty: nothing was detected.
    pub patterns_detected: Vec<String>,
    /// Says what is missing.
    pub insights: Vec<String>,
    /// Always `insufficient_data`.
    pub confidence: String,
}

/// The answer for `pattern_type` `weekly_schedule`, the default.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct WeeklySchedulePatternResult {
    /// Always `weekly_schedule`.
    pub pattern_type: String,
    /// How often the athlete trains on each weekday, counted on their own
    /// civil clock rather than in UTC.
    pub preferred_training_days: Vec<DayFrequency>,
    /// Descriptions of what was detected; empty when training is variable.
    pub patterns_detected: Vec<String>,
    /// Plain-language readings, always at least one.
    pub insights: Vec<String>,
    /// How concentrated training is on particular days, 0 to 100.
    pub consistency_score: f64,
    /// Mean sessions per week over the window.
    pub avg_activities_per_week: f64,
    /// `high`, `medium` or `low`, from the consistency score.
    pub confidence: String,
}

/// How often one weekday is trained on.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct DayFrequency {
    /// The weekday.
    pub day: String,
    /// Sessions counted on it.
    pub frequency: u32,
}

/// The answer for `pattern_type` `training_blocks`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct HardEasyPatternResult {
    /// Always `training_blocks`.
    pub pattern_type: String,
    /// Whether an alternating hard/easy structure was found.
    pub pattern_detected: bool,
    /// How the sessions split by intensity.
    pub intensity_distribution: IntensityDistribution,
    /// Whether easy days follow hard ones often enough.
    pub adequate_recovery: bool,
    /// The description when a pattern was found; empty when none was.
    pub patterns_detected: Vec<String>,
    /// Plain-language readings, always at least one.
    pub insights: Vec<String>,
    /// `medium` when a pattern was detected, `low` when not.
    pub confidence: String,
    /// Why heart rate did not decide which sessions were hard: the athlete's
    /// heart-rate zones are unknown, so only duration and speed did. Null
    /// when the sessions were read against their zones.
    pub hr_zones_unavailable: Option<String>,
}

/// The hard/easy split of a training block.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct IntensityDistribution {
    /// Share of sessions that were hard, as a percentage.
    pub hard_percentage: f64,
    /// Share of sessions that were easy, as a percentage.
    pub easy_percentage: f64,
}

/// The answer for `pattern_type` `progression`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VolumeProgressionResult {
    /// Always `progression`.
    pub pattern_type: String,
    /// `increasing`, `decreasing` or `stable`.
    pub trend: String,
    /// Volume per week over the window, oldest first.
    pub weekly_volumes: Vec<f64>,
    /// The week numbers those volumes belong to, in the same order.
    pub week_numbers: Vec<u32>,
    /// Whether any week jumped sharply above the recent baseline.
    pub volume_spikes_detected: bool,
    /// Which weeks spiked.
    pub spike_weeks: Vec<u32>,
    /// The same readings as `insights`; both are on the wire already.
    pub patterns_detected: Vec<String>,
    /// Plain-language readings, always at least one.
    pub insights: Vec<String>,
    /// Always `medium`.
    pub confidence: String,
}

/// The answer for `pattern_type` `overtraining`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct OvertrainingResult {
    /// Always `overtraining`.
    pub pattern_type: String,
    /// `low`, `moderate` or `high`.
    pub risk_level: String,
    /// The signs that fired; empty when none did.
    pub warning_signs: Vec<String>,
    /// The warning signs, or a note that none were found.
    pub insights: Vec<String>,
    /// Whether hard efforts came too close together.
    pub insufficient_recovery: bool,
    /// Always `medium`.
    pub confidence: String,
    /// What to do about it, graded by risk level.
    pub recommendations: Vec<String>,
    /// Why heart rate did not decide which sessions counted as hard for the
    /// recovery signal: the athlete's heart-rate zones are unknown. Null when
    /// the sessions were read against their zones.
    pub hr_zones_unavailable: Option<String>,
}

// ----------------------------------------------------------------------------
// calculate_metrics
// ----------------------------------------------------------------------------

/// What `calculate_metrics` answers with.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ActivityMetricsResult {
    /// Seconds per kilometre. `duration_seconds / distance_km`, which is what
    /// the handler computes — a client rendering it as minutes is out by 60.
    pub pace: f64,
    /// Kilometres per hour.
    pub speed: f64,
    /// Metres covered per metre climbed, capped by cageux: a description of
    /// the route (hillier scores lower), not a physiological efficiency, and
    /// no published scale grades it. Null when the activity recorded no
    /// distance or no climb.
    pub distance_per_climb_score: Option<f64>,
    /// Why `distance_per_climb_score` is null. Null when there is a score.
    pub distance_per_climb_unavailable: Option<String>,
    /// The maximum heart rate the athlete's zones were cut to; null when none
    /// is known.
    pub max_hr_used: Option<f64>,
    /// Where that maximum came from — `provided` in this call, the saved
    /// `profile`, `estimated_from_age_<age>_<algorithm>` by the configured
    /// max-HR estimator, or `unknown` — so the athlete can judge the number.
    pub max_hr_source: String,
    /// The average heart rate read on the athlete's own zones (cageux's
    /// `VO2max`-tiered Karvonen model): its zone, the zone's name, the
    /// intensity it stands for and its fraction of heart-rate reserve. Null
    /// when there is no heart rate or no zones to read it on.
    pub heart_rate_reading: Option<HeartRateReading>,
    /// Why `heart_rate_reading` is null: no heart rate on the activity, or the
    /// zones lack a resting or maximum heart rate. Null when there is a
    /// reading.
    pub heart_rate_unavailable: Option<String>,
    /// The inputs, echoed in the units the metrics were computed in.
    pub metrics_summary: MetricsInputSummary,
}

/// The activity the metrics were computed from.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct MetricsInputSummary {
    /// Distance in kilometres.
    pub distance_km: f64,
    /// Duration in minutes.
    pub duration_minutes: u64,
    /// Elevation gained in metres.
    pub elevation_meters: f64,
    /// Mean heart rate; absent when the activity carried none.
    pub average_heart_rate: Option<u32>,
}

// ----------------------------------------------------------------------------
// predict_performance
// ----------------------------------------------------------------------------

/// What `predict_performance` answers with.
///
/// Two shapes: a prediction, or a statement of why there isn't one. The
/// no-prediction shape carries an optional `error` because there are two ways
/// to reach it — no VDOT to predict from, and a VDOT the race-time model has
/// no times for — and they differ only in whether there is a fault to report. Modelling them as separate variants would put
/// one variant's required keys inside the other's, and then no client could
/// tell which it had been handed.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum RacePredictionResult {
    /// A prediction was made.
    Predicted(Box<RacePredictionDetail>),
    /// No prediction could be made, and why.
    Unavailable(NoRacePrediction),
}

/// The answer when no race prediction could be made.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct NoRacePrediction {
    /// The sport requested, echoed back.
    pub target_sport: String,
    /// Why there is no prediction, in plain language.
    pub message: String,
    /// The fault, when a computation failed rather than there being nothing
    /// to compute from. Absent when the athlete simply has no VDOT.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Always empty here, and always an array.
    ///
    /// It used to be an empty OBJECT on the two no-history paths and an empty
    /// ARRAY on the failure path — the same key, two JSON types, so a client
    /// reading `predictions.length` got `undefined` for one of them. Typing
    /// the answer is what surfaced it; an array is what the successful shape
    /// sends, so an array is what the empty case sends now.
    pub predictions: Vec<RacePrediction>,
}

/// A race prediction, with the evidence it rests on.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct RacePredictionDetail {
    /// The sport requested, echoed back.
    pub target_sport: String,
    /// The athlete's VDOT, Daniels' performance index, rounded: read from a
    /// performance, never from a `VO2max`.
    pub vdot: f64,
    /// Where the VDOT came from: a VDOT the athlete stated, their best recent
    /// run, or their saved threshold pace.
    pub vdot_source: PredictionVdotSource,
    /// True when the VDOT is an estimate (a recent run or the threshold
    /// pace), which makes the predictions estimates too.
    pub estimated: bool,
    /// One prediction per standard race distance, shortest first.
    pub predictions: Vec<RacePrediction>,
    /// How much to trust it, as a band rather than a number — it comes from
    /// the recency of the best effort and the volume behind it, neither of
    /// which supports a false precision like 0.62.
    pub confidence: String,
    /// How many running activities were considered.
    pub activities_analyzed: usize,
    /// What the prediction assumes, so the athlete can judge it.
    pub notes: Vec<String>,
}

/// Where a prediction's VDOT came from (cageux `resolve_vdot`, in its order).
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PredictionVdotSource {
    /// A VDOT the athlete or coach stated, from a race or as a number, at
    /// most 12 weeks old.
    Stated {
        /// The day it was true, `YYYY-MM-DD`.
        as_of: String,
        /// How it was found, when recorded ("race: 10 km in 41:21").
        #[serde(skip_serializing_if = "Option::is_none")]
        method: Option<String>,
    },
    /// The highest-VDOT run of the last 6 weeks, read as a race: an estimate,
    /// and a lower bound, since a training run reads low.
    RecentRun {
        /// Distance covered, in metres.
        distance_meters: f64,
        /// Time taken, in seconds.
        time_seconds: f64,
        /// Pace as `m:ss`, for reading rather than arithmetic.
        pace_min_km: String,
        /// RFC 3339 timestamp of the run.
        date: String,
    },
    /// Read back from the saved threshold pace on Daniels' curve: an
    /// estimate.
    ThresholdPace {
        /// The saved threshold pace, in seconds per kilometre.
        threshold_pace_sec_per_km: f64,
    },
}

/// A predicted time at one race distance.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct RacePrediction {
    /// The race, by name: `5K`, `10K`, `15K`, `Half Marathon`, `Marathon`.
    pub distance: String,
    /// That race in metres, so a client need not parse the name.
    pub distance_meters: f64,
    /// Predicted time in seconds, rounded.
    pub predicted_time_seconds: f64,
    /// The same time as `h:mm:ss`, for reading.
    pub predicted_time_formatted: String,
    /// The pace it implies, as `m:ss` per kilometre.
    pub predicted_pace_min_km: String,
}

// ----------------------------------------------------------------------------
// calculate_fitness_score
// ----------------------------------------------------------------------------

/// What `calculate_fitness_score` answers with: dravr-cageux's fitness score
/// (carnet#1807).
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum FitnessScoreResult {
    /// A score, its three components and its trend.
    Scored(Box<FitnessScoreDetail>),
    /// No score: nothing in the window, or no heart-rate zones to read the
    /// sessions against.
    NoData(NoFitnessScore),
}

/// The answer when there is no score to give. The score is absent rather
/// than guessed.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct NoFitnessScore {
    /// Days the score covers, or `null` when every fetched activity is
    /// scored.
    pub window_days: Option<u32>,
    /// Days of history fetched.
    pub history_span_days: u32,
    /// The window requested, echoed back.
    pub timeframe: String,
    /// Why there is no score: no activities, none inside the window, or no
    /// heart-rate zones because a resting or maximum heart rate is not saved.
    pub message: String,
    /// How many activities were in the window.
    pub activities_analyzed: usize,
    /// Which providers the answer was built from.
    pub providers_used: ProvidersUsed,
}

/// A fitness score and what produced it.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct FitnessScoreDetail {
    /// Days the score covers, or `null` when every fetched activity is
    /// scored.
    pub window_days: Option<u32>,
    /// Days of history fetched. The training load reads all of it, and the
    /// trend needs a window's worth before the scored one.
    pub history_span_days: u32,
    /// The window requested, echoed back.
    pub timeframe: String,
    /// The score, 0 to 100, rounded: aerobic fitness 40%, strength endurance
    /// 30% and consistency 30%.
    pub fitness_score: i32,
    /// The score computed the same way over the window of equal length before
    /// this one, rounded; `null` when that window held no activity, and for
    /// `all_time`.
    pub previous_fitness_score: Option<i32>,
    /// `improving` or `declining` when the score moved more than 5 points from
    /// the previous window's, `stable` otherwise; `null` without a previous
    /// score.
    pub trend: Option<String>,
    /// The three weighted parts of the score.
    pub components: FitnessComponents,
    /// The athlete's training load today, beside the score: the score does not
    /// read it.
    pub metrics: FitnessLoadMetrics,
    /// How many activities were in the window.
    pub activities_analyzed: usize,
    /// What each part means, so the number is readable without docs.
    pub interpretation: FitnessInterpretation,
    /// Which providers the answer was built from.
    pub providers_used: ProvidersUsed,
}

/// The providers behind an answer, named so a client can say where a number
/// came from rather than implying one source.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ProvidersUsed {
    /// The provider the activities came from.
    pub activity_provider: String,
    /// The sleep provider, when one was asked for and answered.
    pub sleep_provider: Option<String>,
}

/// The three components of a fitness score, each 0 to 100 and rounded.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct FitnessComponents {
    /// Sessions above zone 1, by how far their average heart rate sat above
    /// the athlete's zone 1 ceiling and for how long. Weighted 40%.
    pub aerobic_fitness: f64,
    /// Sessions in zone 3 and above, by average heart rate and duration.
    /// Weighted 30%.
    pub strength_endurance: f64,
    /// Sessions per week in the window against a weekly target. Weighted 30%.
    pub consistency: f64,
}

/// The training load beside the score, rounded.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct FitnessLoadMetrics {
    /// Chronic training load — long-run fitness.
    pub ctl: f64,
    /// Acute training load — recent fatigue.
    pub atl: f64,
    /// Training stress balance — form today: CTL minus ATL at the end of
    /// yesterday.
    pub tsb: f64,
}

/// Plain-language definitions of the score's components and of the training
/// load beside it.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct FitnessInterpretation {
    /// What the aerobic fitness component measures.
    pub aerobic_fitness: String,
    /// What the strength endurance component measures.
    pub strength_endurance: String,
    /// What the consistency component measures.
    pub consistency: String,
    /// What CTL measures.
    pub ctl: String,
}

// ----------------------------------------------------------------------------
// analyze_training_load
// ----------------------------------------------------------------------------

/// What `analyze_training_load` answers with.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum TrainingLoadResult {
    /// The load numbers and what they mean for the next few days.
    Analyzed(Box<TrainingLoadDetail>),
    /// Nothing to analyse, or not enough history for the EMA to converge.
    NoData(NoTrainingLoad),
}

/// The answer when there is no load to report.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct NoTrainingLoad {
    /// Which of the two cases this is — no activities at all, or too little
    /// history for the calculator to produce a load.
    pub message: String,
    /// Which providers were asked. Present on the empty answer too: "we
    /// looked at Garmin and found nothing" and "we looked at nothing" are
    /// different answers, and the athlete is entitled to tell them apart.
    pub providers_used: ProvidersUsed,
}

/// An athlete's training load and the reading of it.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct TrainingLoadDetail {
    /// The load numbers themselves.
    pub load_metrics: LoadMetrics,
    /// Which form band the athlete is in, as a share of their own chronic
    /// load rather than an absolute TSB.
    pub form_band: FormBand,
    /// The band's own label, so a client need not map the enum itself.
    pub form_assessment: String,
    /// What the band says about tapering.
    pub taper_status: String,
    /// Periodization notes, empty when the load suggests none.
    pub periodization_suggestions: Vec<String>,
    /// Where this chronic load sits among training populations.
    pub training_zones: TrainingZone,
    /// Descriptive guidance for the next few days. Never injury risk.
    pub recommendations: Vec<String>,
    /// How many days of TSS history the load was computed over.
    pub activities_analyzed: usize,
    /// The shared reading of form, the same one `get_training_history` uses.
    pub interpretation: FormInterpretation,
    /// Sleep context, present only when a sleep provider was named and
    /// answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_context: Option<LoadRecoveryContext>,
    /// Which providers the answer was built from.
    pub providers_used: ProvidersUsed,
}

/// The training-load numbers, rounded.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct LoadMetrics {
    /// Chronic training load — long-run fitness, at the end of today.
    pub ctl: f64,
    /// Acute training load — recent fatigue, at the end of today.
    pub atl: f64,
    /// Training stress balance — form today: CTL minus ATL at the end of
    /// yesterday, so today's session moves `ctl`/`atl` but not this.
    pub tsb: f64,
    /// CTL at the end of yesterday — the fitness `tsb` is a share of.
    pub form_ctl: f64,
    /// Form as a percentage of `form_ctl`, which is how the band is decided.
    /// `None` when that CTL is too small to divide by.
    pub tsb_pct_of_ctl: Option<f64>,
    /// Weekly TSS totals across the window, oldest week first.
    pub weekly_tss: Vec<WeeklyTss>,
}

/// One week's training stress.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct WeeklyTss {
    /// Weeks since the first day of history, starting at zero.
    pub week: i32,
    /// Total TSS in that week, rounded.
    pub total_tss: f64,
}

/// Where a chronic load sits among training populations.
///
/// `level` and `ctl_range` are decided together from the same CTL, so the
/// named band and the numbers behind it cannot disagree.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct TrainingZone {
    /// Beginner, Intermediate, Advanced, Elite or Very High.
    pub level: String,
    /// The CTL span that level covers, for the athlete to place themselves.
    pub ctl_range: String,
}

/// The sleep side of a load reading.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct LoadRecoveryContext {
    /// Overall sleep quality, 0 to 100.
    pub sleep_quality_score: f64,
    /// The analyser's word for that score.
    pub recovery_status: String,
    /// Whether the night carried an HRV reading at all — distinct from
    /// `hrv_rmssd` being absent, which could also mean the provider omitted
    /// it from a night it did return.
    pub hrv_available: bool,
    /// RMSSD in milliseconds, when the provider reported one.
    pub hrv_rmssd: Option<f64>,
    /// Hours slept.
    pub sleep_hours: f64,
    /// The sleep provider that supplied the night.
    pub sleep_provider: String,
}

// ----------------------------------------------------------------------------
// compare_activities
// ----------------------------------------------------------------------------

/// What `compare_activities` answers with.
///
/// One shape rather than three, discriminated by `comparison_type`. The three
/// modes overlap heavily and, worse, their required keys nest — a
/// `pr_comparison` with no history requires only what every other mode also
/// carries — so as separate untagged variants no client could tell them
/// apart. `comparison_type` is always present and says which mode ran; the
/// fields that mode does not fill are absent.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct CompareActivitiesResult {
    /// The activity that was compared.
    pub activity_id: String,
    /// Which comparison ran: `similar_activities`, `pr_comparison` or
    /// `specific_activity`. It decides which of the fields below are filled.
    pub comparison_type: String,
    /// How many similar activities were found. Only `similar_activities`
    /// reports it, and it reports zero when there were none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison_count: Option<usize>,
    /// The sport, when there was a comparison to make. Absent on the empty
    /// answers, where nothing was compared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sport_type: Option<String>,
    /// The activity compared against. Only `specific_activity`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison_activity_id: Option<String>,
    /// Its title, so the answer reads without a second call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison_activity_name: Option<String>,
    /// Metric-by-metric comparison, for `similar_activities` and
    /// `specific_activity`. Which of `average` or `comparison` each row
    /// carries follows from the mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparisons: Option<Vec<MetricComparison>>,
    /// Personal-record comparison, for `pr_comparison` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_comparisons: Option<Vec<PersonalRecordComparison>>,
    /// Why the comparison could not run — a named activity that does not
    /// exist, for instance. Absent when it ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Plain-language readings, always at least one.
    pub insights: Vec<String>,
}

/// One metric compared against a baseline.
///
/// Every number is `f64`, including power and duration, which the untyped
/// payload sent as integers. Uniform rows are the point of typing them: a
/// client charting `current` should not have to handle two JSON number
/// shapes depending on which metric it landed on.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct MetricComparison {
    /// Which metric: `pace`, `heart_rate`, `distance`, `duration`,
    /// `elevation_gain` or `average_power`.
    pub metric: String,
    /// The value on the activity being compared.
    pub current: f64,
    /// The mean across the similar activities. Present for
    /// `similar_activities`; absent for `specific_activity`, which has a
    /// single `comparison` instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average: Option<f64>,
    /// The value on the one activity compared against. Present for
    /// `specific_activity`; absent for `similar_activities`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison: Option<f64>,
    /// Difference as a percentage of the baseline.
    pub difference_percent: f64,
    /// Whether the difference is an improvement. Absent for metrics where
    /// better has no direction — distance and elevation are what the route
    /// was, not how well it went.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub improved: Option<bool>,
}

/// One metric measured against the athlete's own best.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct PersonalRecordComparison {
    /// Which metric: `distance`, `pace` or `average_power`.
    pub metric: String,
    /// The value on this activity.
    pub current: f64,
    /// The athlete's best for this metric in this sport.
    pub personal_record: f64,
    /// Whether this activity set it.
    pub is_record: bool,
    /// How close it came, as a percentage of the record. Only distance
    /// reports it — for pace, lower is better, so a percentage of the record
    /// would read backwards.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent_of_pr: Option<f64>,
}

// ----------------------------------------------------------------------------
// get_activity_intelligence
// ----------------------------------------------------------------------------

/// The numbers an intelligence analysis is grounded in.
///
/// Computed here, never taken from the model: an LLM asked to restate an
/// athlete's distance will sometimes get it wrong, and these are the figures
/// the summary is supposed to be about.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ActivityPerformanceMetrics {
    /// Distance in kilometres; absent for an activity with none.
    pub distance_km: Option<f64>,
    /// Moving time in minutes.
    pub duration_minutes: Option<f64>,
    /// Elevation gained in metres; absent when the device recorded none.
    pub elevation_meters: Option<f64>,
    /// Mean heart rate; absent without a strap.
    pub average_heart_rate: Option<u32>,
    /// Peak heart rate; absent without a strap.
    pub max_heart_rate: Option<u32>,
    /// Energy in kilocalories, as the provider estimated it.
    pub calories: Option<u32>,
    /// Mean power in watts; absent without a power meter, and for a session
    /// recorded in pieces, whose insights give each piece's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_power: Option<u32>,
    /// Normalized power in watts: the provider's figure, else computed from
    /// the power stream; absent without power, and for a session recorded in
    /// pieces, whose insights give each piece's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_power: Option<f64>,
    /// The FTP saved on the athlete's profile, the bike's, when
    /// `intensity_factor` and `training_stress_score` read a ride's power
    /// against it, even when the provider recorded its own. Absent without
    /// power, without a saved FTP, for another sport
    /// (`intelligence.ftp_unavailable` says which), and for a ride whose
    /// average power alone leaves the provider's TSS standing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ftp_watts: Option<u32>,
    /// Normalized power (average power without it) over `ftp_watts`. Without
    /// `ftp_watts`, the provider's own when it records one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intensity_factor: Option<f64>,
    /// Training stress score: the power against `ftp_watts` over the time
    /// spent moving. Without `ftp_watts`, the provider's own when it records
    /// one. A session recorded in pieces has their sum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub training_stress_score: Option<f64>,
}

/// The analysis itself — the part a language model may write.
///
/// `Deserialize` because it is parsed back OUT of a model's reply: the client
/// LLM is asked for this shape, and an answer that does not fit is wrapped
/// rather than passed through. Before that, whatever the model emitted became
/// the tool's answer unchecked, which is a contract no schema could state.
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ActivityIntelligence {
    /// One or two sentences an athlete reads first.
    pub summary: String,
    /// What stood out, one per entry.
    pub insights: Vec<String>,
    /// What to do next.
    pub recommendations: Vec<String>,
    /// Where the analysis came from: `deterministic` when this server wrote
    /// it, `mcp_sampling` when the client's model did. An athlete should be
    /// able to tell which, and so should a support engineer reading a trace.
    pub source: String,
    /// Why the session's heart rate was not read for intensity: the athlete's
    /// heart-rate zones are unknown. Null when it was read against their
    /// zones (or the session carried no heart rate).
    pub hr_zones_unavailable: Option<String>,
    /// Why the session's power was not read against a threshold: no FTP is
    /// saved for the athlete, or the sport is not cycling, whose FTP the
    /// saved one is. Null when it can be read against their FTP (or the
    /// session carried no power).
    pub ftp_unavailable: Option<String>,
}

/// What `get_activity_intelligence` answers with.
///
/// The identifying fields and the metrics are ours on both paths. Only
/// `intelligence` may come from a model, and only after it parses into the
/// declared shape.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ActivityIntelligenceResult {
    /// The activity analysed.
    pub activity_id: String,
    /// Its sport, as the provider classified it.
    pub activity_type: String,
    /// RFC 3339 timestamp of the analysis, not of the activity.
    pub timestamp: String,
    /// The analysis.
    pub intelligence: ActivityIntelligence,
    /// The figures the analysis is about, computed here.
    pub performance_metrics: ActivityPerformanceMetrics,
    /// Present when the activity asked for did not exist and the most recent
    /// one was analysed instead. Its absence means the activity analysed is
    /// the one asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_selected: Option<AutoSelectedActivity>,
    /// The provider's own figures for this activity, read live: its heart
    /// rate and pace zones with the time spent in each, and its best efforts,
    /// labelled with the provider they come from. Context beside the
    /// analysis, never part of it: Dravr's zones come from the athlete's own
    /// thresholds, and these figures are the provider's, not Dravr's. Absent
    /// when the provider holds none, serves none, or did not answer in time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_context: Option<ProviderActivityContext>,
}

/// Why a different activity was analysed, and which.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct AutoSelectedActivity {
    /// What went wrong with the requested id.
    pub reason: String,
    /// The id actually analysed.
    pub selected_activity: String,
    /// Its name, so a client can say which ride it means.
    pub selected_activity_name: String,
    /// Its date as `YYYY-MM-DD`.
    pub selected_activity_date: String,
    /// The recent activities offered, so the caller can retry with a real id.
    pub available_activities: Vec<String>,
}

// ----------------------------------------------------------------------------
// analyze_weather_impact
// ----------------------------------------------------------------------------

/// The weather as reported, in the units the caller asked for.
///
/// Untagged over the two unit systems: metric carries Celsius and km/h,
/// imperial Fahrenheit and mph. Each arm requires a temperature key the other
/// does not have, which is what lets a client tell them apart — the tool does
/// NOT echo the unit choice inside this block.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum WeatherReading {
    /// Celsius and kilometres per hour.
    Metric(MetricWeather),
    /// Fahrenheit and miles per hour.
    Imperial(ImperialWeather),
}

/// Weather in Celsius and km/h.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct MetricWeather {
    /// Air temperature in degrees Celsius.
    pub temperature_celsius: f32,
    /// Relative humidity as a percentage; absent when the model reported none.
    pub humidity_percentage: Option<f32>,
    /// Wind speed in kilometres per hour; absent likewise.
    pub wind_speed_kmh: Option<f32>,
    /// Sky and precipitation, in words.
    pub conditions: String,
}

/// Weather in Fahrenheit and mph.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ImperialWeather {
    /// Air temperature in degrees Fahrenheit, rounded.
    pub temperature_fahrenheit: f64,
    /// Relative humidity as a percentage; absent when the model reported none.
    pub humidity_percentage: Option<f32>,
    /// Wind speed in miles per hour, to one decimal; absent likewise.
    pub wind_speed_mph: Option<f64>,
    /// Sky and precipitation, in words.
    pub conditions: String,
}

/// How the weather bore on the effort.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct WeatherImpactAssessment {
    /// How much harder the conditions made it. The ENUM, not a string: it
    /// is `#[serde(rename_all = "lowercase")]`, so the wire carries "ideal",
    /// not the Rust name — and the schema lists the four bands a client can
    /// branch on.
    pub difficulty_level: WeatherDifficulty,
    /// Which conditions contributed, one per entry.
    pub impact_factors: Vec<String>,
    /// The adjustment to apply when comparing this effort with a fair-weather
    /// one, so a slow day in the heat is not read as lost fitness.
    pub performance_adjustment: f32,
}

/// What `analyze_weather_impact` answers with.
///
/// `weather` and `impact` are null together: without GPS coordinates there is
/// nothing to look up, and a disabled provider returns nothing to assess.
/// `note` says which of those it was, so a client can tell "we could not" from
/// "there was nothing to report".
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct WeatherImpactResult {
    /// The activity analysed.
    pub activity_id: String,
    /// Its title, so the answer reads without a second call.
    pub activity_name: String,
    /// The conditions at the start, or null.
    pub weather: Option<WeatherReading>,
    /// The assessment, or null.
    pub impact: Option<WeatherImpactAssessment>,
    /// Why there is no weather. Absent when there is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The unit system the numbers are in: `metric` or `imperial`.
    pub units: String,
}
