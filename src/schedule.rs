//! The brightness and colour temperature of lights that are on, every ten minutes,
//! driven by time-ordered keyframes loaded from the YAML configuration.

use serde::{Deserialize, Serialize};

use crate::matter::Light;

/// Asia/Tokyo keeps UTC+9 all year.
const JST: i64 = 9 * 3600;
const DAY_MINUTES: u32 = 24 * 60;

/// When a light keyframe takes effect, as minutes after midnight or solar event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimePoint {
    Fixed {
        minute: u32,
    },
    Sunrise {
        earliest: Option<u32>,
        latest: Option<u32>,
    },
    Sunset {
        earliest: Option<u32>,
        latest: Option<u32>,
    },
}

impl TimePoint {
    /// Resolves this time point to a minute of the day (0..1440) given `(sunrise, sunset)`.
    #[must_use]
    pub fn resolve(self, sun: (u32, u32)) -> u32 {
        let clamp = |mut minute: u32, earliest: Option<u32>, latest: Option<u32>| {
            if let Some(min) = earliest {
                minute = minute.max(min);
            }
            if let Some(max) = latest {
                minute = minute.min(max);
            }
            minute.min(DAY_MINUTES - 1)
        };
        match self {
            Self::Fixed { minute } => minute.min(DAY_MINUTES - 1),
            Self::Sunrise { earliest, latest } => clamp(sun.0, earliest, latest),
            Self::Sunset { earliest, latest } => clamp(sun.1, earliest, latest),
        }
    }
}

/// One time-ordered point in the daily light curve.
/// Between adjacent keyframes, brightness and colour temperature interpolate linearly unless
/// the starting keyframe sets `hold: true`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keyframe {
    pub at: TimePoint,
    /// `CurrentLevel`, 1–254.
    pub level: u8,
    /// Colour temperature in kelvin, 1000–10000.
    pub kelvin: u16,
    /// Hold this keyframe's values until the next keyframe instead of interpolating.
    pub hold: bool,
}

/// One daily label switch scheduled in Asia/Tokyo.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedSwitch {
    /// Minutes after midnight in Asia/Tokyo, 0–1439.
    pub minute: u32,
    /// Name of the label to switch.
    pub label: String,
    pub on: bool,
}

/// Converts a 1–100 percentage to Matter's 1–254 `CurrentLevel`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped into 1..=254 before casting"
)]
#[must_use]
pub fn level_of_percent(percent: u8) -> u8 {
    (f64::from(percent) * 254.0 / 100.0)
        .round()
        .clamp(1.0, 254.0) as u8
}

/// What a label does to its lights besides switching them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Label {
    /// Its lights follow the adjustment while it is not off.
    pub auto: bool,
    /// While it is on, its lights are held at this level and colour temperature.
    pub override_level: Option<u8>,
    pub override_kelvin: Option<u16>,
    /// Last switched on or off; `None` until it is.
    pub on: Option<bool>,
}

impl Label {
    /// The level and kelvin its lights are held at, while it holds them.
    #[must_use]
    pub fn overriding(&self) -> Option<(u8, u16)> {
        self.override_level
            .zip(self.override_kelvin)
            .filter(|_| self.on == Some(true))
    }
}

/// What decides a light's level and colour temperature, by its labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// The first of its labels that overrides, in the order given, holds it here.
    Fixed(u8, u16),
    /// One of its auto labels is not off: the adjustment sets it.
    Auto,
    /// All of its auto labels are off: nothing is written.
    AutoOff,
    /// Under no auto label: nothing is written.
    Manual,
}

/// The rule for a light under `labels`.
pub fn rule<'a>(labels: impl IntoIterator<Item = &'a Label>) -> Rule {
    let labels: Vec<_> = labels.into_iter().collect();
    if let Some((level, kelvin)) = labels.iter().find_map(|l| l.overriding()) {
        Rule::Fixed(level, kelvin)
    } else if labels.iter().any(|l| l.auto && l.on != Some(false)) {
        Rule::Auto
    } else if labels.iter().any(|l| l.auto) {
        Rule::AutoOff
    } else {
        Rule::Manual
    }
}

/// `HH:MM` as minutes after midnight; `00:00` to `23:59` only.
#[must_use]
pub fn minute_of(clock: &str) -> Option<u32> {
    let (hour, minute) = clock.split_once(':')?;
    let digits = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());
    if !digits(hour) || !digits(minute) {
        return None;
    }
    let (hour, minute): (u32, u32) = (hour.parse().ok()?, minute.parse().ok()?);
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

/// The day of the year (1-based) and the minute of the day in Asia/Tokyo at `unix` seconds.
#[must_use]
pub fn local(unix: i64) -> (u32, u32) {
    let local = unix + JST;
    let days = local.div_euclid(86_400);
    let minute = u32::try_from(local.rem_euclid(86_400) / 60).unwrap_or(0);
    let year_start = days_from_civil(civil_year(days), 1, 1);
    (u32::try_from(days - year_start + 1).unwrap_or(1), minute)
}

/// `unix` seconds as an Asia/Tokyo timestamp, `2026-10-05T23:00:00+09:00`.
#[must_use]
pub fn timestamp(unix: i64) -> String {
    stamp(unix + JST, "+09:00")
}

/// `unix` seconds in UTC, `2026-10-21T00:17:00Z`, as the log lines carry their time.
#[must_use]
pub fn utc(unix: i64) -> String {
    stamp(unix, "Z")
}

/// `seconds` from the epoch of a zone as an RFC 3339 timestamp with its `offset`.
fn stamp(seconds: i64, offset: &str) -> String {
    let (year, month, day) = civil(seconds.div_euclid(86_400));
    let seconds = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{offset}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// `minute` of the day as `HH:MM`.
#[must_use]
pub fn clock(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

// Howard Hinnant's civil calendar algorithms.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn civil_year(days: i64) -> i64 {
    civil(days).0
}

pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Sunrise and sunset as minutes of the day in Asia/Tokyo (NOAA's approximation,
/// within a few minutes). Polar day and night clamp to the whole or no day.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the values are rounded and clamped into range before the casts"
)]
#[must_use]
pub fn sun_times(day_of_year: u32, latitude: f64, longitude: f64) -> (u32, u32) {
    let g = 2.0 * std::f64::consts::PI / 365.0 * f64::from(day_of_year.saturating_sub(1));
    let eqtime = 229.18
        * (0.000_075 + 0.001_868 * g.cos()
            - 0.032_077 * g.sin()
            - 0.014_615 * (2.0 * g).cos()
            - 0.040_849 * (2.0 * g).sin());
    let decl = 0.006_918 - 0.399_912 * g.cos() + 0.070_257 * g.sin() - 0.006_758 * (2.0 * g).cos()
        + 0.000_907 * (2.0 * g).sin()
        - 0.002_697 * (3.0 * g).cos()
        + 0.001_48 * (3.0 * g).sin();
    let lat = latitude.to_radians();
    let cos_ha = 90.833_f64.to_radians().cos() / (lat.cos() * decl.cos()) - lat.tan() * decl.tan();
    let ha = cos_ha.clamp(-1.0, 1.0).acos().to_degrees();
    let noon = 720.0 - 4.0 * longitude - eqtime + 540.0;
    let minute = |m: f64| m.round().clamp(0.0, 1439.0) as u32;
    (minute(noon - 4.0 * ha), minute(noon + 4.0 * ha))
}

/// The target `(level, kelvin)` at `minute` of the day from `keyframes`, or `None` when no
/// keyframes are configured.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "interpolated values stay within their u8/u16 endpoint bounds"
)]
#[must_use]
pub fn target_from(minute: u32, sun: (u32, u32), keyframes: &[Keyframe]) -> Option<(u8, u16)> {
    if keyframes.is_empty() {
        return None;
    }
    let mut points: Vec<(u32, usize, Keyframe)> = keyframes
        .iter()
        .enumerate()
        .map(|(idx, &kf)| (kf.at.resolve(sun), idx, kf))
        .collect();
    points.sort_by_key(|&(t, idx, _)| (t, idx));

    let minute = minute.min(DAY_MINUTES - 1);
    let now = i64::from(minute);
    let day = i64::from(DAY_MINUTES);

    let (curr_t, curr, next_t, next) =
        if let Some(pos) = points.iter().rposition(|&(t, _, _)| t <= minute) {
            let (ct, _, curr) = points[pos];
            let (nt, next) = if let Some(&(nt, _, next)) = points.get(pos + 1) {
                (i64::from(nt), next)
            } else {
                (i64::from(points[0].0) + day, points[0].2)
            };
            (i64::from(ct), curr, nt, next)
        } else {
            let (last_t, _, curr) = points[points.len() - 1];
            let (first_t, _, next) = points[0];
            (i64::from(last_t) - day, curr, i64::from(first_t), next)
        };

    if curr.hold || next_t <= curr_t {
        return Some((curr.level, curr.kelvin));
    }
    #[allow(
        clippy::cast_precision_loss,
        reason = "minute spans within 48 hours fit losslessly in f64"
    )]
    let ratio = (now - curr_t) as f64 / (next_t - curr_t) as f64;
    let lerp = |a: f64, b: f64| (a + (b - a) * ratio).round();
    Some((
        lerp(f64::from(curr.level), f64::from(next.level)).clamp(1.0, 254.0) as u8,
        lerp(f64::from(curr.kelvin), f64::from(next.kelvin)).clamp(1000.0, 10000.0) as u16,
    ))
}

/// What to send one light; `None` where it does not support the control.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Target {
    pub level: Option<u8>,
    pub mireds: Option<u16>,
}

/// Fits `level` and `kelvin` into the ranges `light` reports.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the values are rounded and clamped into range before the casts"
)]
#[must_use]
pub fn fit(level: u8, kelvin: u16, light: &Light) -> Target {
    Target {
        level: light
            .levels
            .map(|(min, max)| level.clamp(min.max(1), max.max(min.max(1)))),
        mireds: light.mireds.map(|(min, max)| {
            let mireds = (1_000_000.0 / f64::from(kelvin)).round() as u16;
            mireds.clamp(min, max.max(min))
        }),
    }
}

/// Why a light was left alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Skip {
    /// Every auto label of the light is off; nothing is written until one is on.
    AllOff,
    /// Under no auto label.
    Manual,
    /// Held at a label's override.
    #[serde(rename = "override")]
    Overridden,
    Disabled,
    NoResponse,
    /// Supports neither level nor colour temperature.
    Unsupported,
    /// Already sent these values.
    Unchanged,
    /// Ignored in the ledger.
    Ignored,
}

/// How many minutes back a run takes up the label schedules it missed, as when a run before
/// it took over a minute; beyond that, as after home-link was stopped, they are left.
pub const CATCH_UP: i64 = 10;

/// The minutes, in Unix minutes, whose label schedules a run at `minute` takes after the run
/// at `last`.
#[must_use]
pub fn minutes_due(last: Option<i64>, minute: i64) -> std::ops::RangeInclusive<i64> {
    let first = last.map_or(minute, |last| (last + 1).max(minute - CATCH_UP + 1));
    first..=minute
}

/// How far a light's reported level and colour temperature may sit from what was sent before
/// it counts as moved: a bulb may round what it is sent.
const LEVEL_SLACK: u8 = 2;
const MIREDS_SLACK: u16 = 5;

/// What to send `light` for the `goal` level and kelvin, before its On/Off is
/// read again: only the values that differ from `last` sent, or from what the light reports
/// now, as after it was switched off and on at the wall; or why to send nothing.
///
/// # Errors
/// The reason the light is left alone.
pub fn plan(
    light: &Light,
    enabled: bool,
    goal: (u8, u16),
    last: Option<Target>,
) -> Result<Target, Skip> {
    let target = fit(goal.0, goal.1, light);
    let last = last.unwrap_or(Target {
        level: None,
        mireds: None,
    });
    // A value the light no longer reports was not kept; send it again.
    let last = Target {
        level: last.level.filter(|sent| {
            light
                .level_now
                .is_none_or(|now| now.abs_diff(*sent) <= LEVEL_SLACK)
        }),
        mireds: last.mireds.filter(|sent| {
            light
                .mireds_now
                .is_none_or(|now| now.abs_diff(*sent) <= MIREDS_SLACK)
        }),
    };
    let changed = Target {
        level: target.level.filter(|v| last.level != Some(*v)),
        mireds: target.mireds.filter(|v| last.mireds != Some(*v)),
    };
    if !enabled {
        Err(Skip::Disabled)
    } else if !light.reachable {
        Err(Skip::NoResponse)
    } else if target.level.is_none() && target.mireds.is_none() {
        Err(Skip::Unsupported)
    } else if changed.level.is_none() && changed.mireds.is_none() {
        Err(Skip::Unchanged)
    } else {
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKYO: (f64, f64) = (35.6895, 139.6917);

    fn at(hour: u32, minute: u32) -> u32 {
        hour * 60 + minute
    }

    fn near(actual: u32, expected: u32) -> bool {
        actual.abs_diff(expected) <= 3
    }

    fn sample_curve() -> Vec<Keyframe> {
        vec![
            Keyframe {
                at: TimePoint::Fixed { minute: at(0, 0) },
                level: 26,
                kelvin: 2700,
                hold: true,
            },
            Keyframe {
                at: TimePoint::Sunrise {
                    earliest: Some(at(5, 0)),
                    latest: None,
                },
                level: 51,
                kelvin: 2700,
                hold: false,
            },
            Keyframe {
                at: TimePoint::Fixed { minute: at(10, 0) },
                level: 203,
                kelvin: 5000,
                hold: false,
            },
            Keyframe {
                at: TimePoint::Sunset {
                    earliest: None,
                    latest: None,
                },
                level: 203,
                kelvin: 5000,
                hold: false,
            },
            Keyframe {
                at: TimePoint::Fixed { minute: at(22, 0) },
                level: 51,
                kelvin: 2700,
                hold: true,
            },
        ]
    }

    #[test]
    fn local_time_is_tokyo_day_of_year_and_minute() {
        assert_eq!(local(1_791_208_800), (278, at(23, 0)));
        assert_eq!(local(1_798_731_000), (1, 30));
        assert_eq!(local(1_861_844_400), (366, at(12, 0)));
        assert_eq!(timestamp(1_791_208_800), "2026-10-05T23:00:00+09:00");
        assert_eq!(clock(at(5, 7)), "05:07");
    }

    #[test]
    fn sunrise_and_sunset_in_tokyo_match_the_almanac() {
        let (rise, set) = sun_times(278, TOKYO.0, TOKYO.1);
        assert!(
            near(rise, at(5, 39)) && near(set, at(17, 24)),
            "{rise} {set}"
        );
        let (rise, set) = sun_times(172, TOKYO.0, TOKYO.1);
        assert!(
            near(rise, at(4, 25)) && near(set, at(19, 0)),
            "{rise} {set}"
        );
        let (rise, set) = sun_times(356, TOKYO.0, TOKYO.1);
        assert!(
            near(rise, at(6, 47)) && near(set, at(16, 32)),
            "{rise} {set}"
        );
        assert_eq!(sun_times(356, 80.0, 0.0).0, sun_times(356, 80.0, 0.0).1);
        let (rise, set) = sun_times(172, 80.0, 139.0);
        assert!(rise < set, "{rise} {set}");
    }

    #[test]
    fn empty_keyframes_disables_light_target() {
        assert_eq!(target_from(at(12, 0), (at(6, 0), at(18, 0)), &[]), None);
    }

    #[test]
    fn keyframes_hold_and_interpolate_through_the_day() {
        let curve = sample_curve();
        let sun = (at(6, 0), at(18, 0));
        // Late night holds at (26, 2700) until sunrise.
        assert_eq!(target_from(at(0, 0), sun, &curve), Some((26, 2700)));
        assert_eq!(target_from(at(5, 59), sun, &curve), Some((26, 2700)));
        // Sunrise starts linear ramp to 10:00.
        assert_eq!(target_from(at(6, 0), sun, &curve), Some((51, 2700)));
        assert_eq!(target_from(at(8, 0), sun, &curve), Some((127, 3850)));
        assert_eq!(target_from(at(10, 0), sun, &curve), Some((203, 5000)));
        // Daytime stays constant between 10:00 and sunset.
        assert_eq!(target_from(at(14, 0), sun, &curve), Some((203, 5000)));
        // Sunset ramps down to 22:00.
        assert_eq!(target_from(at(18, 0), sun, &curve), Some((203, 5000)));
        assert_eq!(target_from(at(20, 0), sun, &curve), Some((127, 3850)));
        // Night holds from 22:00 until midnight.
        assert_eq!(target_from(at(22, 0), sun, &curve), Some((51, 2700)));
        assert_eq!(target_from(at(23, 59), sun, &curve), Some((51, 2700)));
    }

    #[test]
    fn earliest_and_latest_clamp_solar_events() {
        let curve = sample_curve();
        // Early summer sunrise at 04:25 is clamped to 05:00.
        let sun = (at(4, 25), at(19, 0));
        assert_eq!(target_from(at(4, 30), sun, &curve), Some((26, 2700)));
        assert_eq!(target_from(at(5, 0), sun, &curve), Some((51, 2700)));
        assert_eq!(target_from(at(7, 30), sun, &curve), Some((127, 3850)));
    }

    #[test]
    fn wrap_around_before_first_keyframe_uses_previous_day_last_keyframe() {
        let keyframes = vec![
            Keyframe {
                at: TimePoint::Fixed { minute: at(6, 0) },
                level: 100,
                kelvin: 3000,
                hold: false,
            },
            Keyframe {
                at: TimePoint::Fixed { minute: at(18, 0) },
                level: 200,
                kelvin: 5000,
                hold: false,
            },
        ];
        // Halfway between 18:00 yesterday and 06:00 today is 00:00.
        assert_eq!(
            target_from(at(0, 0), (at(6, 0), at(18, 0)), &keyframes),
            Some((150, 4000))
        );
    }

    #[test]
    fn percent_maps_to_matter_level() {
        assert_eq!(level_of_percent(1), 3);
        assert_eq!(level_of_percent(20), 51);
        assert_eq!(level_of_percent(80), 203);
        assert_eq!(level_of_percent(100), 254);
    }

    fn bulb(levels: Option<(u8, u8)>, mireds: Option<(u16, u16)>) -> Light {
        Light {
            node_id: 1,
            endpoint: 1,
            bridged: false,
            reachable: true,
            on: Some(true),
            product: None,
            levels,
            mireds,
            level_now: None,
            mireds_now: None,
        }
    }

    #[test]
    fn targets_fit_each_lights_range() {
        let t2 = bulb(Some((1, 254)), Some((153, 370)));
        assert_eq!(
            fit(40, 2700, &t2),
            Target {
                level: Some(40),
                mireds: Some(370)
            }
        );
        assert_eq!(fit(40, 2000, &t2).mireds, Some(370));
        assert_eq!(fit(40, 10000, &t2).mireds, Some(153));
        assert_eq!(fit(0, 5000, &bulb(Some((0, 254)), None)).level, Some(1));
        assert_eq!(fit(254, 5000, &bulb(Some((1, 200)), None)).level, Some(200));
        assert_eq!(
            fit(40, 5000, &bulb(None, None)),
            Target {
                level: None,
                mireds: None
            }
        );
    }

    #[test]
    fn disabled_unreachable_and_unsupported_lights_are_left_alone() {
        let t2 = bulb(Some((1, 254)), Some((153, 370)));
        let night = (102, 3000);
        assert_eq!(plan(&t2, false, night, None), Err(Skip::Disabled));
        let unreachable = Light {
            reachable: false,
            ..t2.clone()
        };
        assert_eq!(plan(&unreachable, true, night, None), Err(Skip::NoResponse));
        assert_eq!(
            plan(&bulb(None, None), true, night, None),
            Err(Skip::Unsupported)
        );
        assert_eq!(
            plan(&t2, true, night, None),
            Ok(Target {
                level: Some(102),
                mireds: Some(333)
            })
        );
    }

    #[test]
    fn only_values_that_changed_since_the_last_send_are_sent() {
        let t2 = bulb(Some((1, 254)), Some((153, 370)));
        let sent = Target {
            level: Some(102),
            mireds: Some(333),
        };
        assert_eq!(
            plan(&t2, true, (102, 3000), Some(sent)),
            Err(Skip::Unchanged)
        );
        assert_eq!(
            plan(&t2, true, (105, 3000), Some(sent)),
            Ok(Target {
                level: Some(105),
                mireds: None
            })
        );
        assert_eq!(
            plan(&t2, true, (102, 3100), Some(sent)),
            Ok(Target {
                level: None,
                mireds: Some(323)
            })
        );
    }

    #[test]
    fn the_minutes_due_are_those_since_the_last_run_up_to_ten() {
        assert_eq!(minutes_due(None, 100), 100..=100);
        assert_eq!(minutes_due(Some(99), 100), 100..=100);
        assert_eq!(minutes_due(Some(97), 100), 98..=100);
        assert_eq!(minutes_due(Some(50), 100), 91..=100);
        assert!(minutes_due(Some(100), 100).is_empty(), "same minute");
        assert!(minutes_due(Some(101), 100).is_empty(), "future minute");
    }

    #[test]
    fn a_light_no_longer_at_the_values_last_sent_is_sent_them_again() {
        let sent = Target {
            level: Some(102),
            mireds: Some(333),
        };
        let at = |level_now, mireds_now| Light {
            level_now,
            mireds_now,
            ..bulb(Some((1, 254)), Some((153, 370)))
        };
        for light in [
            at(Some(102), Some(333)),
            at(Some(104), Some(328)),
            at(None, None),
        ] {
            assert_eq!(
                plan(&light, true, (102, 3000), Some(sent)),
                Err(Skip::Unchanged)
            );
        }
        assert_eq!(
            plan(&at(Some(254), Some(153)), true, (102, 3000), Some(sent)),
            Ok(sent)
        );
        assert_eq!(
            plan(&at(Some(254), Some(333)), true, (102, 3000), Some(sent)),
            Ok(Target {
                level: Some(102),
                mireds: None
            })
        );
    }

    fn label(auto: bool, fixed: Option<(u8, u16)>, on: Option<bool>) -> Label {
        Label {
            auto,
            override_level: fixed.map(|f| f.0),
            override_kelvin: fixed.map(|f| f.1),
            on,
        }
    }

    #[test]
    fn a_lights_labels_decide_whether_it_is_held_adjusted_or_left() {
        let ambient = label(true, None, None);
        let ambient_off = label(true, None, Some(false));
        let living = label(true, None, Some(true));
        let game = label(false, Some((203, 5000)), Some(true));
        let game_released = label(false, Some((203, 5000)), Some(false));
        let work = label(false, Some((254, 5000)), Some(true));
        let hallway = label(false, None, Some(true));
        assert_eq!(rule([&ambient, &game]), Rule::Fixed(203, 5000));
        assert_eq!(rule([&work, &game]), Rule::Fixed(254, 5000));
        assert_eq!(rule([&ambient_off, &game]), Rule::Fixed(203, 5000));
        assert_eq!(rule([&ambient, &game_released]), Rule::Auto);
        assert_eq!(rule([&ambient_off, &living]), Rule::Auto);
        assert_eq!(rule([&ambient_off]), Rule::AutoOff);
        assert_eq!(rule([&hallway, &game_released]), Rule::Manual);
        assert_eq!(rule([]), Rule::Manual);
        assert_eq!(rule([&label(false, Some((1, 1000)), None)]), Rule::Manual);
        let half = Label {
            override_level: Some(10),
            on: Some(true),
            ..Label::default()
        };
        assert_eq!(half.overriding(), None);
    }

    #[test]
    fn schedule_times_are_two_digit_hours_and_minutes() {
        assert_eq!(minute_of("00:00"), Some(0));
        assert_eq!(minute_of("05:00"), Some(300));
        assert_eq!(minute_of("23:59"), Some(1439));
        for bad in [
            "24:00", "5:00", "05:60", "0500", "05:0", "-1:00", "aa:bb", "05:00 ", "",
        ] {
            assert_eq!(minute_of(bad), None, "{bad}");
        }
    }

    #[test]
    fn utc_is_the_time_the_log_lines_carry() {
        assert_eq!(utc(1_792_541_825), "2026-10-21T00:17:05Z");
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
    }
}
