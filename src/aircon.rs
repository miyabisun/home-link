//! What a room's sensor tells the air conditioner under the same label, governed by a [`Rule`]
//! loaded from the YAML configuration.
//!
//! The air conditioner hears infrared only and beeps at every frame, so a command goes out only
//! when it differs from what its child last took; once on, the air conditioner's own
//! thermostat holds the setpoint.

use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Cool,
    Heat,
    Dry,
}

impl Mode {
    /// The Thermostat's `SystemMode` for the mode; `None` for the others (Auto, Fan only).
    #[must_use]
    pub const fn from_system_mode(mode: u64) -> Option<Self> {
        match mode {
            3 => Some(Self::Cool),
            4 => Some(Self::Heat),
            8 => Some(Self::Dry),
            _ => None,
        }
    }
}

/// What the air conditioner is told; a frame carries the whole state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "power", rename_all = "snake_case")]
pub enum Command {
    Off,
    On { mode: Mode, celsius: u8 },
}

/// The air conditioner as its child last took it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Running {
    pub on: bool,
    pub mode: Option<Mode>,
    /// The heating and cooling setpoints in 0.01℃.
    pub heating: Option<i64>,
    pub cooling: Option<i64>,
}

/// Thresholds and setpoints for automatic air conditioner control, loaded from configuration.
/// An empty rule disables automatic control.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    /// Above this room temperature (℃), cool to [`Self::cool_to`].
    pub cool_above: Option<f64>,
    /// Cooling setpoint in whole ℃ (16–32).
    pub cool_to: Option<u8>,
    /// Below this room temperature (℃), stop anything other than heating.
    pub stop_below: Option<f64>,
    /// Below this room temperature (℃), heat to [`Self::heat_to`].
    pub heat_below: Option<f64>,
    /// Heating setpoint in whole ℃ (16–32).
    pub heat_to: Option<u8>,
    /// From this room temperature (℃) up, stop heating.
    pub heat_until: Option<f64>,
}

const MIN_SETPOINT: u8 = 16;
const MAX_SETPOINT: u8 = 32;
const MIN_THRESHOLD: f64 = -40.0;
const MAX_THRESHOLD: f64 = 60.0;

impl Rule {
    /// True when no threshold or setpoint is configured.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.cool_above.is_none()
            && self.cool_to.is_none()
            && self.stop_below.is_none()
            && self.heat_below.is_none()
            && self.heat_to.is_none()
            && self.heat_until.is_none()
    }

    /// Checks that configured thresholds and setpoints are in range and mutually consistent.
    ///
    /// # Errors
    /// A message explaining the first problem found.
    pub fn validate(&self) -> Result<(), String> {
        let check_temp = |name: &str, value: Option<f64>| -> Result<(), String> {
            if let Some(v) = value
                && (!v.is_finite() || !(MIN_THRESHOLD..=MAX_THRESHOLD).contains(&v))
            {
                return Err(format!(
                    "{name} は{MIN_THRESHOLD}〜{MAX_THRESHOLD}℃で指定してください"
                ));
            }
            Ok(())
        };
        check_temp("cool_above", self.cool_above)?;
        check_temp("stop_below", self.stop_below)?;
        check_temp("heat_below", self.heat_below)?;
        check_temp("heat_until", self.heat_until)?;

        match (self.cool_above, self.cool_to) {
            (Some(_), None) | (None, Some(_)) => {
                return Err("cool_above と cool_to は両方一緒に指定してください".into());
            }
            (Some(_), Some(to)) if !(MIN_SETPOINT..=MAX_SETPOINT).contains(&to) => {
                return Err(format!(
                    "cool_to は{MIN_SETPOINT}〜{MAX_SETPOINT}℃で指定してください"
                ));
            }
            _ => {}
        }
        match (self.heat_below, self.heat_to) {
            (Some(_), None) | (None, Some(_)) => {
                return Err("heat_below と heat_to は両方一緒に指定してください".into());
            }
            (Some(_), Some(to)) if !(MIN_SETPOINT..=MAX_SETPOINT).contains(&to) => {
                return Err(format!(
                    "heat_to は{MIN_SETPOINT}〜{MAX_SETPOINT}℃で指定してください"
                ));
            }
            _ => {}
        }
        if let (Some(heat_below), Some(heat_until)) = (self.heat_below, self.heat_until)
            && heat_below >= heat_until
        {
            return Err("heat_below は heat_until より低くしてください".into());
        }
        if let (Some(heat_below), Some(cool_above)) = (self.heat_below, self.cool_above)
            && heat_below >= cool_above
        {
            return Err("heat_below は cool_above より低くしてください".into());
        }
        if let (Some(stop_below), Some(cool_above)) = (self.stop_below, self.cool_above)
            && stop_below >= cool_above
        {
            return Err("stop_below は cool_above より低くしてください".into());
        }
        if let (Some(heat_until), Some(cool_above)) = (self.heat_until, self.cool_above)
            && heat_until > cool_above
        {
            return Err("heat_until は cool_above 以下にしてください".into());
        }
        Ok(())
    }
}

/// Resolves the active rule for an air conditioner with `label_names`: the first matching label
/// entry wins (an empty entry explicitly disables control for that label); otherwise `"default"`.
#[must_use]
pub fn rule_for<'a>(rules: &'a BTreeMap<String, Rule>, label_names: &[&str]) -> Option<&'a Rule> {
    for &label in label_names {
        if let Some(rule) = rules.get(label) {
            return (!rule.is_empty()).then_some(rule);
        }
    }
    rules.get("default").filter(|rule| !rule.is_empty())
}

/// Why a run sends what it sends, with the room's ℃ and the rule thresholds applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Why {
    /// Above `cool_above`: cooling to `to`.
    Hot { room: f64, above: f64, to: u8 },
    /// Above `cool_above` and cooling at `to` already.
    Cooling { room: f64, above: f64, to: u8 },
    /// Below `heat_below`: heating to `to`.
    Cold { room: f64, below: f64, to: u8 },
    /// Below `heat_below` and heating at `to` already.
    Heating { room: f64, below: f64, to: u8 },
    /// Below `stop_below` while running other than heating: stopping it.
    Cooled { room: f64, below: f64 },
    /// Heating below `heat_until` (or without `heat_until`): left heating.
    StillHeating { room: f64 },
    /// From `heat_until` up while heating: stopping it.
    Warmed { room: f64, until: f64 },
    /// Below `stop_below` and off already.
    Stopped { room: f64 },
    /// Outside any active threshold: left as it is.
    Idle {
        room: f64,
        low: Option<f64>,
        high: Option<f64>,
    },
}

/// What one run sends, if anything, and why.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decision {
    pub send: Option<Command>,
    pub why: Why,
}

/// What the room at `room` ℃ calls for from the air conditioner running as `running` under `rule`.
#[must_use]
pub fn decide(room: f64, running: Running, rule: &Rule) -> Decision {
    let heating = running.on && running.mode == Some(Mode::Heat);
    let (send, why) = if let Some((above, to)) =
        rule.cool_above.zip(rule.cool_to).filter(|&(a, _)| room > a)
    {
        let cooling = running.on && running.mode == Some(Mode::Cool);
        if cooling && running.cooling == Some(i64::from(to) * 100) {
            (None, Why::Cooling { room, above, to })
        } else {
            let cool = Command::On {
                mode: Mode::Cool,
                celsius: to,
            };
            (Some(cool), Why::Hot { room, above, to })
        }
    } else if let Some((below, to)) = rule.heat_below.zip(rule.heat_to).filter(|&(b, _)| room < b) {
        if heating && running.heating == Some(i64::from(to) * 100) {
            (None, Why::Heating { room, below, to })
        } else {
            let heat = Command::On {
                mode: Mode::Heat,
                celsius: to,
            };
            (Some(heat), Why::Cold { room, below, to })
        }
    } else if heating {
        if let Some(until) = rule.heat_until.filter(|&u| room >= u) {
            (Some(Command::Off), Why::Warmed { room, until })
        } else {
            (None, Why::StillHeating { room })
        }
    } else if let Some(below) = rule.stop_below.filter(|&b| room < b) {
        if running.on {
            (Some(Command::Off), Why::Cooled { room, below })
        } else {
            (None, Why::Stopped { room })
        }
    } else {
        (
            None,
            Why::Idle {
                room,
                low: rule.stop_below,
                high: rule.cool_above,
            },
        )
    };
    Decision { send, why }
}

fn celsius(value: f64) -> String {
    format!("{value:.1}℃")
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "threshold values are bounded within -40..=60"
)]
fn threshold_num(value: f64) -> String {
    let rounded = value.round();
    if (value - rounded).abs() < 1e-9 {
        format!("{}", rounded as i64)
    } else {
        format!("{value:.1}")
    }
}

fn threshold(value: f64) -> String {
    format!("{}℃", threshold_num(value))
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Hot { room, above, to } => write!(
                f,
                "室温が{}で{}を超えたため、冷房{}℃にする",
                celsius(room),
                threshold(above),
                to
            ),
            Self::Cooling { room, above, to } => write!(
                f,
                "室温が{}で{}を超えているが、冷房{}℃で運転中",
                celsius(room),
                threshold(above),
                to
            ),
            Self::Cold { room, below, to } => write!(
                f,
                "室温が{}で{}を下回ったため、暖房{}℃にする",
                celsius(room),
                threshold(below),
                to
            ),
            Self::Heating { room, below, to } => write!(
                f,
                "室温が{}で{}を下回っているが、暖房{}℃で運転中",
                celsius(room),
                threshold(below),
                to
            ),
            Self::Cooled { room, below } => write!(
                f,
                "室温が{}で{}を下回ったため、エアコンを止める",
                celsius(room),
                threshold(below)
            ),
            Self::StillHeating { room } => {
                write!(f, "室温が{}で、暖房中のため続ける", celsius(room))
            }
            Self::Warmed { room, until } => write!(
                f,
                "室温が{}で{}以上になったため、暖房を止める",
                celsius(room),
                threshold(until)
            ),
            Self::Stopped { room } => {
                write!(f, "室温が{}で、止まっているためそのまま", celsius(room))
            }
            Self::Idle {
                room,
                low: Some(low),
                high: Some(high),
            } => write!(
                f,
                "室温が{}で{}〜{}のため、変えない",
                celsius(room),
                threshold_num(low),
                threshold(high)
            ),
            Self::Idle { room, .. } => {
                write!(f, "室温が{}で条件外のため、変えない", celsius(room))
            }
        }
    }
}

/// One write to the air conditioner's endpoint, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// `cluster/attribute` and its value.
    Write(&'static str, i64),
    /// On/Off's On or Off command.
    Switch(bool),
}

pub const SYSTEM_MODE: &str = "513/28";
pub const COOLING_SETPOINT: &str = "513/17";
pub const HEATING_SETPOINT: &str = "513/18";
pub const FAN_MODE: &str = "514/0";

/// Degrees between the heating and cooling setpoints, at least the Auto mode's dead band.
pub const SETPOINT_GAP: i64 = 2;

/// The writes that put `command` on an air conditioner whose cooling setpoint is now
/// `cooling_now` (0.01℃): setpoints in an order that keeps them [`SETPOINT_GAP`] apart throughout.
#[must_use]
pub fn steps(command: Command, cooling_now: Option<i64>) -> Vec<Step> {
    let Command::On { mode, celsius } = command else {
        return vec![Step::Switch(false)];
    };
    let celsius = i64::from(celsius);
    let (heating, cooling, system_mode) = match mode {
        Mode::Heat => (celsius, celsius + SETPOINT_GAP, 4),
        Mode::Cool => (celsius - SETPOINT_GAP, celsius, 3),
        Mode::Dry => (celsius - SETPOINT_GAP, celsius, 8),
    };
    let lowering = cooling_now.is_some_and(|now| cooling * 100 < now);
    let (heating, cooling) = (
        Step::Write(HEATING_SETPOINT, heating * 100),
        Step::Write(COOLING_SETPOINT, cooling * 100),
    );
    let setpoints = if lowering {
        [heating, cooling]
    } else {
        [cooling, heating]
    };
    let mut steps = setpoints.to_vec();
    // FanMode Auto (5): the child reads its first FanMode, Off, as Auto too.
    steps.extend([
        Step::Write(SYSTEM_MODE, system_mode),
        Step::Write(FAN_MODE, 5),
        Step::Switch(true),
    ]);
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(mode: Mode, celsius: u8) -> Command {
        Command::On { mode, celsius }
    }

    const SAMPLE: Rule = Rule {
        cool_above: Some(25.0),
        cool_to: Some(25),
        stop_below: Some(22.0),
        heat_below: Some(15.0),
        heat_to: Some(20),
        heat_until: Some(22.0),
    };

    const OFF: Running = Running {
        on: false,
        mode: Some(Mode::Cool),
        heating: Some(2300),
        cooling: Some(2500),
    };
    const COOLING: Running = Running { on: true, ..OFF };
    const HEATING: Running = Running {
        on: true,
        mode: Some(Mode::Heat),
        heating: Some(2000),
        cooling: Some(2200),
    };

    fn sent(room: f64, running: Running) -> Option<Command> {
        decide(room, running, &SAMPLE).send
    }

    #[test]
    fn below_heat_threshold_heats_whatever_it_runs() {
        for running in [OFF, COOLING] {
            assert_eq!(sent(14.9, running), Some(on(Mode::Heat, 20)));
        }
        let warmer = Running {
            heating: Some(2200),
            ..HEATING
        };
        assert_eq!(sent(10.0, warmer), Some(on(Mode::Heat, 20)));
        assert_eq!(sent(14.9, HEATING), None);
        assert_eq!(
            decide(14.9, HEATING, &SAMPLE).why,
            Why::Heating {
                room: 14.9,
                below: 15.0,
                to: 20
            }
        );
    }

    #[test]
    fn below_stop_threshold_stops_anything_but_heating() {
        let auto = Running {
            mode: None,
            ..COOLING
        };
        let dry = Running {
            mode: Some(Mode::Dry),
            ..COOLING
        };
        for running in [COOLING, auto, dry] {
            assert_eq!(sent(21.9, running), Some(Command::Off));
        }
        assert_eq!(sent(15.0, COOLING), Some(Command::Off));
        assert_eq!(sent(21.9, OFF), None);
        assert_eq!(sent(15.0, HEATING), None);
        assert_eq!(sent(21.9, HEATING), None);
        assert_eq!(
            decide(21.9, HEATING, &SAMPLE).why,
            Why::StillHeating { room: 21.9 }
        );
    }

    #[test]
    fn from_heat_until_heating_stops() {
        for room in [22.0, 24.0, 25.0] {
            assert_eq!(sent(room, HEATING), Some(Command::Off));
        }
        assert_eq!(
            decide(22.0, HEATING, &SAMPLE).why,
            Why::Warmed {
                room: 22.0,
                until: 22.0
            }
        );
        let stopped = Running {
            on: false,
            ..HEATING
        };
        assert_eq!(sent(22.0, stopped), None);
    }

    #[test]
    fn above_cool_threshold_cools_whatever_it_runs() {
        for running in [OFF, HEATING] {
            assert_eq!(sent(25.1, running), Some(on(Mode::Cool, 25)));
        }
        let colder = Running {
            cooling: Some(2600),
            ..COOLING
        };
        assert_eq!(sent(30.0, colder), Some(on(Mode::Cool, 25)));
        assert_eq!(sent(25.1, COOLING), None);
        assert_eq!(
            decide(25.1, COOLING, &SAMPLE).why,
            Why::Cooling {
                room: 25.1,
                above: 25.0,
                to: 25
            }
        );
    }

    #[test]
    fn between_stop_and_cool_nothing_but_heating_is_touched() {
        for running in [OFF, COOLING] {
            assert_eq!(sent(22.0, running), None);
            assert_eq!(sent(25.0, running), None);
        }
    }

    #[test]
    fn partial_rules_only_enforce_configured_thresholds() {
        let cool_only = Rule {
            cool_above: Some(27.5),
            cool_to: Some(26),
            ..Rule::default()
        };
        assert_eq!(cool_only.validate(), Ok(()));
        assert_eq!(decide(27.6, OFF, &cool_only).send, Some(on(Mode::Cool, 26)));
        assert_eq!(
            decide(27.6, OFF, &cool_only).why.to_string(),
            "室温が27.6℃で27.5℃を超えたため、冷房26℃にする"
        );
        // No heat or stop threshold: cold room is left alone.
        assert_eq!(decide(10.0, COOLING, &cool_only).send, None);
        assert_eq!(
            decide(24.0, OFF, &cool_only).why.to_string(),
            "室温が24.0℃で条件外のため、変えない"
        );
    }

    #[test]
    fn rule_for_picks_label_override_before_default_and_empty_disables() {
        let custom = Rule {
            cool_above: Some(27.0),
            cool_to: Some(26),
            ..Rule::default()
        };
        let mut rules = BTreeMap::new();
        rules.insert("default".into(), SAMPLE);
        rules.insert("living".into(), custom);
        rules.insert("bedroom".into(), Rule::default());

        assert_eq!(rule_for(&rules, &["living", "空調"]), Some(&custom));
        assert_eq!(rule_for(&rules, &["bedroom", "空調"]), None);
        assert_eq!(rule_for(&rules, &["other"]), Some(&SAMPLE));
        assert_eq!(rule_for(&BTreeMap::new(), &["other"]), None);
    }

    #[test]
    fn invalid_rules_are_rejected() {
        assert_eq!(SAMPLE.validate(), Ok(()));
        assert_eq!(Rule::default().validate(), Ok(()));
        let bad_rules = [
            Rule {
                cool_above: Some(25.0),
                ..Rule::default()
            },
            Rule {
                cool_to: Some(25),
                ..Rule::default()
            },
            Rule {
                cool_above: Some(25.0),
                cool_to: Some(15),
                ..Rule::default()
            },
            Rule {
                heat_below: Some(15.0),
                ..Rule::default()
            },
            Rule {
                heat_below: Some(15.0),
                heat_to: Some(33),
                ..Rule::default()
            },
            Rule {
                heat_below: Some(22.0),
                heat_to: Some(20),
                heat_until: Some(22.0),
                ..Rule::default()
            },
            Rule {
                cool_above: Some(22.0),
                cool_to: Some(21),
                stop_below: Some(22.0),
                ..Rule::default()
            },
            Rule {
                cool_above: Some(20.0),
                cool_to: Some(20),
                heat_below: Some(21.0),
                heat_to: Some(20),
                ..Rule::default()
            },
            Rule {
                cool_above: Some(24.0),
                cool_to: Some(24),
                heat_until: Some(25.0),
                ..Rule::default()
            },
            Rule {
                cool_above: Some(f64::NAN),
                cool_to: Some(25),
                ..Rule::default()
            },
        ];
        for bad in bad_rules {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_reason_says_the_room_and_what_was_done() {
        assert_eq!(
            decide(14.04, OFF, &SAMPLE).why.to_string(),
            "室温が14.0℃で15℃を下回ったため、暖房20℃にする"
        );
        assert_eq!(
            decide(21.5, COOLING, &SAMPLE).why.to_string(),
            "室温が21.5℃で22℃を下回ったため、エアコンを止める"
        );
        assert_eq!(
            decide(22.4, HEATING, &SAMPLE).why.to_string(),
            "室温が22.4℃で22℃以上になったため、暖房を止める"
        );
        assert_eq!(
            decide(24.0, COOLING, &SAMPLE).why.to_string(),
            "室温が24.0℃で22〜25℃のため、変えない"
        );
        assert_eq!(
            decide(27.5, OFF, &SAMPLE).why.to_string(),
            "室温が27.5℃で25℃を超えたため、冷房25℃にする"
        );
        assert_eq!(
            decide(25.5, COOLING, &SAMPLE).why.to_string(),
            "室温が25.5℃で25℃を超えているが、冷房25℃で運転中"
        );
    }

    #[test]
    fn writes_setpoints_apart_mode_fan_then_on() {
        let cool = on(Mode::Cool, 25);
        let heat = on(Mode::Heat, 25);
        let tail = [Step::Write(FAN_MODE, 5), Step::Switch(true)];
        assert_eq!(
            steps(cool, Some(2400)),
            [
                [
                    Step::Write(COOLING_SETPOINT, 2500),
                    Step::Write(HEATING_SETPOINT, 2300)
                ]
                .as_slice(),
                &[Step::Write(SYSTEM_MODE, 3)],
                &tail,
            ]
            .concat()
        );
        assert_eq!(
            steps(heat, Some(2500)),
            [
                [
                    Step::Write(COOLING_SETPOINT, 2700),
                    Step::Write(HEATING_SETPOINT, 2500)
                ]
                .as_slice(),
                &[Step::Write(SYSTEM_MODE, 4)],
                &tail,
            ]
            .concat()
        );
        assert_eq!(
            steps(on(Mode::Dry, 24), Some(2700)),
            [
                [
                    Step::Write(HEATING_SETPOINT, 2200),
                    Step::Write(COOLING_SETPOINT, 2400)
                ]
                .as_slice(),
                &[Step::Write(SYSTEM_MODE, 8)],
                &tail,
            ]
            .concat()
        );
        assert_eq!(steps(cool, None)[0], Step::Write(COOLING_SETPOINT, 2500));
        assert_eq!(steps(Command::Off, Some(2500)), [Step::Switch(false)]);
    }
}
