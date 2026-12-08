// SPDX-FileCopyrightText: 2026 The SCOURGE Project contributors
// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms: see the repository NOTICE and the LIVI attribution.

//! Gen5W range/outside-temperature source for the native CarPlay engine.
//!
//! The public session-bus getters are the reliable read path on the owner's
//! 260128 unit: `get_distance_to_empty()` returned 321 km and
//! `askTemperatureClu()` returned 3 with unit 1 (C) in the 2026-12-08 parked
//! probe. `NotifyOutsideTemp` did not fire, so this adapter polls instead.
//! It only publishes values that were actually read; missing or invalid
//! values stay absent.

use std::process::Command;
use std::time::Duration;

use livi_cp::helper_sock::HelperSock;
use livi_cp::manager::{CpCmd, CpHandle};
use livi_cp::vehicle_state::Gauges;
use serde_json::{json, Map, Value};

const DEST: &str = "com.lge.hkmc.avn.appfunc.appphev";
const PHEV_PATH: &str = "/PhevInterface";
const PHEV_INTERFACE: &str = "com.lge.hkmc.avn.appfunc.appphev.phevinterface";
const APP_PATH: &str = "/com/lge/hkmc/avn/appfunc/appphev";
const APP_INTERFACE: &str = "com.lge.hkmc.avn.appfunc.appInterface";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VehicleSnapshot {
    pub range_km: Option<f64>,
    pub outside_temp_c: Option<f64>,
}

pub trait Runner: Send + Sync {
    fn run(&self, args: &[String]) -> Result<String, String>;
}

#[derive(Clone)]
pub struct SystemRunner {
    bus_address: Option<String>,
}

impl SystemRunner {
    pub fn new() -> Self {
        Self {
            bus_address: session_bus_address(),
        }
    }
}

impl Runner for SystemRunner {
    fn run(&self, args: &[String]) -> Result<String, String> {
        let mut command = Command::new("dbus-send");
        command.args(args);
        if let Some(address) = &self.bus_address {
            command.env("DBUS_SESSION_BUS_ADDRESS", address);
        }
        let output = command
            .output()
            .map_err(|e| format!("dbus-send: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("dbus-send: {}", stderr.trim()));
        }
        String::from_utf8(output.stdout).map_err(|e| format!("dbus-send output: {e}"))
    }
}

#[derive(Clone)]
pub struct DbusPhevSource<R: Runner + Clone> {
    runner: R,
}

impl DbusPhevSource<SystemRunner> {
    pub fn from_session() -> Self {
        Self {
            runner: SystemRunner::new(),
        }
    }
}

impl<R: Runner + Clone> DbusPhevSource<R> {
    pub fn poll(&self) -> Result<VehicleSnapshot, String> {
        let range = self
            .number(PHEV_PATH, PHEV_INTERFACE, "get_distance_to_empty")
            .ok()
            .filter(|v| v.is_finite() && (0.0..=65_535.0).contains(v));
        let raw_temp = self.number(APP_PATH, APP_INTERFACE, "askTemperatureClu").ok();
        let unit = self.number(APP_PATH, APP_INTERFACE, "askTemperatureUnitClu").ok();
        let outside_temp_c = match (raw_temp, unit) {
            (Some(temp), Some(1.0)) if (-100.0..=100.0).contains(&temp) => Some(temp),
            (Some(temp), Some(0.0)) if (-148.0..=212.0).contains(&temp) => {
                Some((temp - 32.0) * 5.0 / 9.0)
            }
            _ => None,
        };
        Ok(VehicleSnapshot {
            range_km: range,
            outside_temp_c,
        })
    }

    fn number(&self, path: &str, interface: &str, method: &str) -> Result<f64, String> {
        let args = vec![
            "--session".to_string(),
            "--print-reply".to_string(),
            "--reply-timeout=3000".to_string(),
            format!("--dest={DEST}"),
            path.to_string(),
            format!("{interface}.{method}"),
        ];
        parse_scalar(&self.runner.run(&args)?)
    }
}

fn parse_scalar(output: &str) -> Result<f64, String> {
    for line in output.lines().rev() {
        let line = line.trim();
        for prefix in ["int32 ", "uint32 ", "int64 ", "uint64 ", "double "] {
            if let Some(value) = line.strip_prefix(prefix) {
                return value
                    .trim()
                    .parse::<f64>()
                    .map_err(|e| format!("bad numeric reply {line:?}: {e}"));
            }
        }
    }
    Err("no numeric dbus-send reply".into())
}

/// The gauge map the phone's range display consumes.
pub fn gauges(snapshot: &VehicleSnapshot) -> Option<Gauges> {
    let mut map = Map::new();
    if let Some(range) = snapshot.range_km {
        map.insert("rangeKm".into(), json!(range));
    }
    (!map.is_empty()).then_some(map)
}

/// The helper `vehicle-status` JSON: range in km and outside temperature in
/// whole degrees Celsius, matching LIVI's `CpTelemetry` mapping.
pub fn status(snapshot: &VehicleSnapshot) -> Option<Value> {
    let mut map = Map::new();
    if let Some(range) = snapshot.range_km {
        map.insert(
            "range".into(),
            json!(range.round().clamp(0.0, 65_535.0) as u32),
        );
    }
    if let Some(temp) = snapshot.outside_temp_c {
        map.insert("outsideTemperature".into(), json!(temp.round() as i64));
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

#[derive(Clone)]
pub struct TelemetryAdapter {
    cp: CpHandle,
    helper: HelperSock,
}

impl TelemetryAdapter {
    pub fn new(cp: CpHandle, helper: HelperSock) -> Self {
        Self { cp, helper }
    }

    pub async fn publish(&self, snapshot: &VehicleSnapshot) {
        if let Some(gauges) = gauges(snapshot) {
            self.cp.send(CpCmd::Gauges(gauges));
        }
        if let Some(status) = status(snapshot) {
            let _ = self.helper.send_vehicle_status(&status).await;
        }
    }
}

/// Poll the car and publish only changes. A failed poll leaves the last
/// published values alone; it never synthesizes a zero.
pub async fn run<R>(source: DbusPhevSource<R>, adapter: TelemetryAdapter, interval: Duration)
where
    R: Runner + Clone + 'static,
{
    let mut last = VehicleSnapshot::default();
    loop {
        let source = source.clone();
        if let Ok(Ok(snapshot)) = tokio::task::spawn_blocking(move || source.poll()).await
            && snapshot != last
        {
            adapter.publish(&snapshot).await;
            last = snapshot;
        }
        tokio::time::sleep(interval).await;
    }
}

fn session_bus_address() -> Option<String> {
    if let Ok(address) = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        && !address.is_empty()
    {
        return Some(address);
    }
    if let Ok(text) = std::fs::read_to_string("/tmp/session_appmgr.env") {
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("DBUS_SESSION_BUS_ADDRESS=") {
                let value = value.trim().trim_matches('"').trim_matches('\'');
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    std::fs::read_to_string("/tmp/session_appmgr")
        .ok()
        .and_then(|text| {
            text.split(',')
                .next()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct Mock {
        replies: Arc<Mutex<VecDeque<String>>>,
    }

    impl Mock {
        fn new(replies: &[&str]) -> Self {
            Self {
                replies: Arc::new(Mutex::new(replies.iter().map(|s| s.to_string()).collect())),
            }
        }
    }

    impl Runner for Mock {
        fn run(&self, _args: &[String]) -> Result<String, String> {
            self.replies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
                .ok_or_else(|| "no mock reply".to_string())
        }
    }

    fn source(replies: &[&str]) -> DbusPhevSource<Mock> {
        DbusPhevSource {
            runner: Mock::new(replies),
        }
    }

    #[test]
    fn reads_range_and_celsius_temperature() {
        let snapshot = source(&["int32 321", "int32 3", "int32 1"]).poll().unwrap();
        assert_eq!(
            snapshot,
            VehicleSnapshot {
                range_km: Some(321.0),
                outside_temp_c: Some(3.0),
            }
        );
    }

    #[test]
    fn converts_fahrenheit_and_drops_invalid_range() {
        let snapshot = source(&["int32 -1", "double 41", "int32 0"]).poll().unwrap();
        assert_eq!(snapshot.range_km, None);
        assert_eq!(snapshot.outside_temp_c, Some(5.0));
    }

    #[test]
    fn a_bad_temperature_unit_leaves_the_value_absent() {
        let snapshot = source(&["int32 321", "int32 3", "int32 9"]).poll().unwrap();
        assert_eq!(
            snapshot,
            VehicleSnapshot {
                range_km: Some(321.0),
                outside_temp_c: None,
            }
        );
    }

    #[test]
    fn parses_the_dbus_scalar_forms() {
        assert_eq!(parse_scalar("int32 321").unwrap(), 321.0);
        assert_eq!(parse_scalar("uint32 7").unwrap(), 7.0);
        assert_eq!(parse_scalar("double -1.5").unwrap(), -1.5);
        assert!(parse_scalar("string \"\" ").is_err());
    }

    #[test]
    fn gauges_and_status_use_the_livi_keys() {
        let snapshot = VehicleSnapshot {
            range_km: Some(321.4),
            outside_temp_c: Some(3.2),
        };
        assert_eq!(
            gauges(&snapshot),
            Some(Map::from_iter([("rangeKm".to_string(), json!(321.4))]))
        );
        assert_eq!(
            status(&snapshot),
            Some(json!({"range": 321, "outsideTemperature": 3}))
        );
    }

    #[test]
    fn missing_values_stay_absent() {
        let snapshot = VehicleSnapshot::default();
        assert!(gauges(&snapshot).is_none());
        assert!(status(&snapshot).is_none());
    }
}
