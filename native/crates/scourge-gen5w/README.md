<!-- SPDX-FileCopyrightText: 2026 The SCOURGE Project contributors -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Gen5W vehicle data adapter

`src/vehicle_data.rs` adds the first phone-facing vehicle values for the
native engine:

- `DbusPhevSource` polls the public session-bus getters
  `get_distance_to_empty()` and `askTemperatureClu()` /
  `askTemperatureUnitClu()` through `dbus-send`.
- `TelemetryAdapter` publishes `rangeKm` as a LIVI gauge and sends
  `range` / `outsideTemperature` through the helper `vehicle-status`
  command, matching `livi-core`'s `CpTelemetry` keys.
- Missing, negative, non-finite or out-of-range values stay absent; no zero
  is synthesized.
- `vehicle_dump` is a one-shot read-only probe. On 2026-12-08 it returned
  **range 317 km, outside temperature 3 °C** on the owner's car.
- `scourge-engine --vehicle-poll` starts the 5 s poll loop when that flag is
  used; it is not a service and is not installed by the package builder.

Odometer, per-wheel TPMS and the active charging connector are **not**
available from the public D-Bus or the visible `can0`/`can1` buses while
parked. They stay absent until a real source is proven.

Build/test:

```sh
cargo test --locked --offline -p scourge-gen5w
cargo zigbuild --release --locked --target x86_64-unknown-linux-gnu.2.25 \
  -p scourge-gen5w --bin vehicle_dump
python3 scripts/gen5w/check-glibc.py --max 2.25 \
  target/x86_64-unknown-linux-gnu/release/vehicle_dump
```
