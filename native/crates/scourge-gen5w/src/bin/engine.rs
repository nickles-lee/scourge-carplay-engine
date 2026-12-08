// SPDX-FileCopyrightText: 2026 The SCOURGE Project contributors
// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms: see the repository NOTICE and the LIVI attribution.

//! WIP CarPlay engine skeleton.
//!
//! This constructs the real LIVI CarPlay stack context and starts its manager
//! with an inert media backend. It does not claim USB, run AirPlay, open audio
//! or touch the vehicle. Its purpose is to prove the linked session code at
//! the target ABI and to provide the integration seam for the vendor media
//! backend.

use std::sync::Arc;

use livi_cp::info::{DisplayConfig, Icon, InfoConfig, Insets};
use livi_cp::media::{AudioRequest, AudioStream, Media, MicRequest, VideoStatus};
use livi_cp::stack::StackConfig;
use livi_cp::{identity, manager, pairings};
use scourge_gen5w::bridge;
use tokio::sync::{broadcast, watch};

struct NullMedia {
    started: broadcast::Sender<(u32, u32)>,
}

impl NullMedia {
    fn new() -> Self {
        let (started, _) = broadcast::channel(1);
        Self { started }
    }
}

impl Media for NullMedia {
    async fn open_screen(&self, _cluster: bool, _key: [u8; 32]) -> (u16, u32) {
        (0, 0)
    }

    fn set_screen_active(&self, _receiver: u32, _active: bool) {}

    fn close_screen(&self, _receiver: u32) {}

    async fn open_audio(&self, _key: [u8; 32], _req: AudioRequest) -> AudioStream {
        AudioStream {
            id: 0,
            data_port: 0,
            control_port: 0,
        }
    }

    fn set_audio_active(&self, _stream: u32, _active: bool) {}

    fn set_audio_volume(&self, _stream: u32, _level: f64, _ramp_ms: u32) {}

    fn audio_output_delay(&self, _stream: u32) -> Option<u32> {
        None
    }

    fn close_audio(&self, _stream: u32) {}

    fn open_mic(&self, _key: [u8; 32], _req: MicRequest) -> u32 {
        0
    }

    fn close_mic(&self, _id: u32) {}

    fn audio_started(&self) -> broadcast::Receiver<(u32, u32)> {
        self.started.subscribe()
    }

    fn play_video(&self, _url: String, _audio_device: String, _muted: bool) {}

    fn set_video_rate(&self, _rate: f64) {}

    fn seek_video(&self, _seconds: f64) {}

    fn set_video_muted(&self, _muted: bool) {}

    fn stop_video(&self) {}

    fn set_video_shown(&self, _shown: bool) {}

    fn video_status(&self) -> Option<VideoStatus> {
        None
    }
}

fn main_config() -> InfoConfig {
    InfoConfig {
        device_name: "SCOURGE".into(),
        device_id: "AA:BB:CC:DD:EE:FF".into(),
        bt_mac: "11:22:33:44:55:66".into(),
        source_version: "1.0".into(),
        hevc: false,
        video_playback: false,
        main: DisplayConfig {
            width_pixels: 1920,
            height_pixels: 720,
            fps: Some(60),
            view_area: Some(Insets::default()),
            safe_area: Some(Insets {
                top: 0,
                bottom: 0,
                left: 12,
                right: 12,
            }),
            safe_area_draw_outside: Some(true),
            ..Default::default()
        },
        cluster: None,
        entertainment_sample_rate: 48000,
        disable_audio_output: false,
        oem_label: "SCOURGE".into(),
        icons: Vec::<Icon>::new(),
        right_hand_drive: false,
        theme_displays: None,
        appearance_setting: 1,
    }
}

fn stack_config() -> StackConfig {
    StackConfig {
        info: main_config(),
        audio_device: String::new(),
        audio_input_device: String::new(),
        vehicle_climate: false,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        app_build_date: "2026-12-08".into(),
        cluster_url: String::new(),
        vehicle_variant: String::new(),
        engines: livi_cp::vehicle_state::Engines::default(),
        cluster_content: None,
        images: Vec::new(),
    }
}

fn state_dir_arg() -> std::path::PathBuf {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = args
        .windows(2)
        .find(|pair| pair[0] == "--state-dir")
        .map(|pair| pair[1].clone())
        .unwrap_or_else(|| "/rw_data/scourge-carplay".into());
    std::path::PathBuf::from(dir)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = state_dir_arg();
    std::fs::create_dir_all(&dir)?;
    let identity = identity::load_or_create(&dir.join("identity.json"));
    let pairings = pairings::Pairings::new(dir.join("pairings.json"));
    let helper = livi_cp::helper_sock::HelperSock::new(dir.join("cp-bt.sock"));
    let vehicle_helper = helper.clone();
    let (_config_tx, config_rx) = watch::channel(stack_config());
    let ctx = livi_cp::stack::StackCtx {
        identity,
        pairings,
        helper,
        media: Arc::new(NullMedia::new()),
        config: config_rx,
        refresh: None,
        debug: false,
        video_capture: None,
    };
    let (events, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
    let handle = manager::start(None, Arc::new(ctx), events);
    handle.send(manager::CpCmd::NightModes([false; 4]));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let mut event_count = 0;
    while event_rx.try_recv().is_ok() {
        event_count += 1;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--vehicle-poll") {
        use scourge_gen5w::vehicle_data::{DbusPhevSource, TelemetryAdapter, run};
        let adapter = TelemetryAdapter::new(handle.clone(), vehicle_helper);
        tokio::spawn(run(
            DbusPhevSource::from_session(),
            adapter,
            std::time::Duration::from_secs(5),
        ));
        println!("vehicle polling enabled (range + outside temperature; WIP)");
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
    }
    if args.iter().any(|arg| arg == "--selftest") {
        let socket = args
            .windows(2)
            .find(|pair| pair[0] == "--bridge")
            .map(|pair| pair[1].as_str())
            .unwrap_or("/run/scourge-carplay-bridge/bridge.sock");
        match bridge::status(socket) {
            Ok(value) => println!("bridge {value}"),
            Err(e) => println!("bridge unavailable: {e}"),
        }
    }
    println!(
        "engine context started (WIP: inert media, no USB/audio/vehicle); state={} events={event_count}",
        dir.display()
    );
    Ok(())
}
