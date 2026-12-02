//! Unified YAML configuration for air conditioners, light curves, daily schedules and routines.
//!
//! When no configuration file is loaded, every automation defaults to off (empty).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde_norway::{Mapping, Value};

use crate::{aircon, scene, schedule};

/// Maximum configuration file size, in bytes.
pub const MAX_BYTES: usize = 64 * 1024;

const TOP_KEYS: [&str; 4] = ["aircon", "lights", "schedules", "scenes"];

/// All home automation rules loaded from one YAML document.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    /// Raw YAML document as read (empty when unconfigured).
    pub yaml: String,
    /// Air conditioner rules keyed by label name, or `"default"`.
    pub aircon: BTreeMap<String, aircon::Rule>,
    /// Daily light curve keyframes (empty disables automatic light tuning).
    pub lights: Vec<schedule::Keyframe>,
    /// Daily label ON/OFF schedules (Asia/Tokyo).
    pub schedules: Vec<schedule::TimedSwitch>,
    /// Named multi-step routines.
    pub scenes: Vec<scene::Scene>,
}

/// Reads and validates a YAML configuration file from `path`.
///
/// # Errors
/// Returns an error if the file cannot be read or fails YAML/semantic validation.
pub fn load(path: &Path) -> Result<Config, String> {
    let yaml = std::fs::read_to_string(path)
        .map_err(|e| format!("設定ファイル {} を読めません: {e}", path.display()))?;
    parse(&yaml)
}

/// Parses and validates a unified configuration document.
///
/// # Errors
/// Returns a message describing the first syntax or validation problem.
pub fn parse(yaml: &str) -> Result<Config, String> {
    if yaml.len() > MAX_BYTES {
        return Err(format!("設定が大きすぎます（{MAX_BYTES}バイトまで）"));
    }
    let document: Value =
        serde_norway::from_str(yaml).map_err(|e| format!("YAMLとして読めません: {e}"))?;
    let root = match document {
        Value::Null => {
            return Ok(Config {
                yaml: yaml.to_owned(),
                ..Config::default()
            });
        }
        Value::Mapping(map) => map,
        _ => return Err("設定はYAMLのオブジェクト（キーと値）で書いてください".into()),
    };

    for key in root.keys() {
        let Some(name) = key.as_str() else {
            return Err("トップレベルのキーは文字列にしてください".into());
        };
        if !TOP_KEYS.contains(&name) {
            return Err(format!(
                "不明なキー「{name}」（使えるキー: {}）",
                TOP_KEYS.join("・")
            ));
        }
    }

    let aircon = match root.get("aircon") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(value) => parse_aircon(value)?,
    };
    let lights = match root.get("lights") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => parse_lights(value)?,
    };
    let schedules = match root.get("schedules") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => parse_schedules(value)?,
    };
    let scenes = match root.get("scenes") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Mapping(map)) => {
            scene::parse_mapping(map).map_err(|e| format!("scenes: {e}"))?
        }
        Some(_) => return Err("scenes は操作名とステップのマップで書いてください".into()),
    };

    Ok(Config {
        yaml: yaml.to_owned(),
        aircon,
        lights,
        schedules,
        scenes,
    })
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_aircon(value: &Value) -> Result<BTreeMap<String, aircon::Rule>, String> {
    let Value::Mapping(map) = value else {
        return Err("aircon は default またはラベル名をキーにしたマップで書いてください".into());
    };
    let mut rules = BTreeMap::new();
    for (key, item) in map {
        let name = scalar_text(key)
            .filter(|name| !name.is_empty())
            .ok_or("aircon のキー名が空です")?;
        let rule: aircon::Rule = match item {
            Value::Null => aircon::Rule::default(),
            _ => {
                serde_norway::from_value(item.clone()).map_err(|e| format!("aircon.{name}: {e}"))?
            }
        };
        rule.validate().map_err(|e| format!("aircon.{name}: {e}"))?;
        rules.insert(name, rule);
    }
    Ok(rules)
}

fn parse_lights(value: &Value) -> Result<Vec<schedule::Keyframe>, String> {
    let Value::Sequence(items) = value else {
        return Err("lights はキーフレームの配列で書いてください".into());
    };
    let mut keyframes = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let label = format!("lights[{}]", index + 1);
        let Value::Mapping(map) = item else {
            return Err(format!("{label}: オブジェクトで書いてください"));
        };
        keyframes.push(parse_keyframe(map).map_err(|e| format!("{label}: {e}"))?);
    }
    Ok(keyframes)
}

fn parse_keyframe(map: &Mapping) -> Result<schedule::Keyframe, String> {
    const ALLOWED: [&str; 6] = ["at", "earliest", "latest", "level", "percent", "kelvin"];
    for key in map.keys() {
        let Some(name) = key.as_str() else {
            return Err("キーは文字列にしてください".into());
        };
        if name != "hold" && !ALLOWED.contains(&name) {
            return Err(format!("不明な項目「{name}」"));
        }
    }
    let at_raw = map
        .get("at")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or("at を \"HH:MM\"・\"sunrise\"・\"sunset\" のどれかで指定してください")?;
    let parse_opt_clock = |key: &str| -> Result<Option<u32>, String> {
        match map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => schedule::minute_of(s)
                .map(Some)
                .ok_or_else(|| format!("{key} は HH:MM（00:00〜23:59）で指定してください")),
            Some(_) => Err(format!("{key} は HH:MM の文字列で指定してください")),
        }
    };
    let earliest = parse_opt_clock("earliest")?;
    let latest = parse_opt_clock("latest")?;
    if let (Some(min), Some(max)) = (earliest, latest)
        && min > max
    {
        return Err("earliest は latest 以下にしてください".into());
    }
    let at = match at_raw {
        "sunrise" => schedule::TimePoint::Sunrise { earliest, latest },
        "sunset" => schedule::TimePoint::Sunset { earliest, latest },
        clock => {
            if earliest.is_some() || latest.is_some() {
                return Err("earliest・latest は sunrise・sunset にだけ指定できます".into());
            }
            let minute = schedule::minute_of(clock)
                .ok_or("at は HH:MM（00:00〜23:59）・sunrise・sunset のどれかです")?;
            schedule::TimePoint::Fixed { minute }
        }
    };

    let level = match (map.get("level"), map.get("percent")) {
        (Some(_), Some(_)) => {
            return Err("level と percent はどちらか1つだけ指定してください".into());
        }
        (None, None) => {
            return Err("level（1〜254）または percent（1〜100）を指定してください".into());
        }
        (Some(val), None) => val
            .as_u64()
            .and_then(|v| u8::try_from(v).ok())
            .filter(|v| (1..=254).contains(v))
            .ok_or("level は1〜254の整数で指定してください")?,
        (None, Some(val)) => {
            let p = val
                .as_u64()
                .and_then(|v| u8::try_from(v).ok())
                .filter(|v| (1..=100).contains(v))
                .ok_or("percent は1〜100の整数で指定してください")?;
            schedule::level_of_percent(p)
        }
    };

    let kelvin = map
        .get("kelvin")
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())
        .filter(|v| (1000..=10000).contains(v))
        .ok_or("kelvin は1000〜10000の整数で指定してください")?;

    let hold = match map.get("hold") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("hold は true か false で指定してください".into()),
    };

    Ok(schedule::Keyframe {
        at,
        level,
        kelvin,
        hold,
    })
}

fn parse_schedules(value: &Value) -> Result<Vec<schedule::TimedSwitch>, String> {
    let Value::Sequence(items) = value else {
        return Err("schedules は配列で書いてください".into());
    };
    let mut out = Vec::with_capacity(items.len());
    let mut seen = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let prefix = format!("schedules[{}]", index + 1);
        let Value::Mapping(map) = item else {
            return Err(format!("{prefix}: オブジェクトで書いてください"));
        };
        for key in map.keys() {
            let Some(name) = key.as_str() else {
                return Err(format!("{prefix}: キーは文字列にしてください"));
            };
            if !matches!(name, "at" | "on" | "off") {
                return Err(format!("{prefix}: 不明な項目「{name}」"));
            }
        }
        let minute = map
            .get("at")
            .and_then(Value::as_str)
            .and_then(schedule::minute_of)
            .ok_or_else(|| format!("{prefix}: at は HH:MM（00:00〜23:59）で指定してください"))?;
        let (label, on) = match (map.get("on"), map.get("off")) {
            (Some(v), None) => (
                scalar_text(v)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("{prefix}: on にラベル名を書いてください"))?,
                true,
            ),
            (None, Some(v)) => (
                scalar_text(v)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("{prefix}: off にラベル名を書いてください"))?,
                false,
            ),
            _ => {
                return Err(format!(
                    "{prefix}: on と off のどちらか1つだけを書いてください"
                ));
            }
        };
        if !seen.insert((minute, label.clone())) {
            return Err(format!(
                "{prefix}: ラベル「{label}」の {} が重複しています",
                schedule::clock(minute)
            ));
        }
        out.push(schedule::TimedSwitch { minute, label, on });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_document_disables_all_automation() {
        for raw in ["", "   \n# comment\n", "{}"] {
            let config = parse(raw).expect("empty yaml parses");
            assert!(config.aircon.is_empty(), "{raw:?}");
            assert!(config.lights.is_empty(), "{raw:?}");
            assert!(config.schedules.is_empty(), "{raw:?}");
            assert!(config.scenes.is_empty(), "{raw:?}");
        }
    }

    #[test]
    fn parses_full_unified_configuration() {
        let yaml = r#"
aircon:
  default:
    cool_above: 25.0
    cool_to: 25
    stop_below: 22.0
    heat_below: 15.0
    heat_to: 20
    heat_until: 22.0
  bedroom:
    cool_above: 26.5
    cool_to: 26

lights:
  - at: "00:00"
    level: 26
    kelvin: 2700
    hold: true
  - at: sunrise
    earliest: "05:00"
    percent: 20
    kelvin: 2700
  - at: "10:00"
    percent: 80
    kelvin: 5000
  - at: sunset
    level: 203
    kelvin: 5000
  - at: "22:00"
    level: 51
    kelvin: 2700
    hold: true

schedules:
  - at: "00:00"
    on: razor
  - at: "05:00"
    off: razor

scenes:
  おやすみ:
    - off: room
    - door: lock
  帰宅:
    - on: 空調
    - near: 100
      wait: 30
    - door: unlock
"#;
        let config = parse(yaml).expect("valid config");
        assert_eq!(config.aircon.len(), 2);
        assert_eq!(config.aircon["default"].cool_above, Some(25.0));
        assert_eq!(config.aircon["bedroom"].cool_above, Some(26.5));
        assert_eq!(config.lights.len(), 5);
        assert_eq!(config.lights[1].level, 51);
        assert_eq!(config.lights[2].level, 203);
        assert!(config.lights[0].hold, "midnight keyframe holds");
        assert_eq!(config.schedules.len(), 2);
        assert_eq!(
            config.schedules[0],
            schedule::TimedSwitch {
                minute: 0,
                label: "razor".into(),
                on: true,
            }
        );
        assert_eq!(config.scenes.len(), 2);
        assert_eq!(config.scenes[0].name, "おやすみ");
        assert_eq!(config.scenes[1].name, "帰宅");
    }

    #[test]
    fn rejects_unknown_keys_and_invalid_values() {
        for bad in [
            "unknown: 1",
            "aircon:\n  default:\n    cool_above: 25\n",
            "aircon:\n  default:\n    foo: 1\n",
            "lights:\n  - at: \"06:00\"\n    earliest: \"05:00\"\n    level: 100\n    kelvin: 4000\n",
            "lights:\n  - at: sunrise\n    earliest: \"07:00\"\n    latest: \"06:00\"\n    level: 100\n    kelvin: 4000\n",
            "lights:\n  - at: \"06:00\"\n    level: 100\n    percent: 50\n    kelvin: 4000\n",
            "lights:\n  - at: \"06:00\"\n    level: 0\n    kelvin: 4000\n",
            "lights:\n  - at: \"06:00\"\n    level: 100\n    kelvin: 999\n",
            "schedules:\n  - at: \"25:00\"\n    on: razor\n",
            "schedules:\n  - at: \"00:00\"\n    on: razor\n    off: razor\n",
            "schedules:\n  - at: \"00:00\"\n    on: razor\n  - at: \"00:00\"\n    off: razor\n",
            "scenes:\n  bad:\n    - nope: x\n",
        ] {
            assert!(parse(bad).is_err(), "should fail: {bad:?}");
        }
    }
}
