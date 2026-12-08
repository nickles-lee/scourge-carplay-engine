// SPDX-FileCopyrightText: 2026 The SCOURGE Project contributors
// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms: see the repository NOTICE and the LIVI attribution.

//! One-shot read-only Gen5W range/outside-temperature probe.

use scourge_gen5w::vehicle_data::DbusPhevSource;

fn main() {
    match DbusPhevSource::from_session().poll() {
        Ok(snapshot) => println!(
            "range_km={:?} outside_temp_c={:?}",
            snapshot.range_km, snapshot.outside_temp_c
        ),
        Err(e) => {
            eprintln!("vehicle data unavailable: {e}");
            std::process::exit(1);
        }
    }
}
