//! Marvin HAL bridge: connects VK Capsule Alice logic to the stock MTS Marvin
//! `giechalsrv` D-Bus HAL (LED ring + hardware buttons) without replacing or
//! stopping `giechalsrv`, `smartspeaker*` or `bleServer`.
//!
//! - Reads `/tmp/ring.fifo` (written by `capsula-alice` exactly like `ring_daemon`)
//!   and translates ring commands into `ru.mts.IGiecHal.jsonMethod` calls
//!   (`setLedState`, `renderVolumeLevel`).
//! - Listens to `ru.mts.IGiecHal.jsonEvent` (`keyPressed`) and maps volume keys
//!   to ALSA `PCM_Airplay` + Alice volume IPC, `network` key to a local wake
//!   trigger, and syncs the `giechalsrv` mute flag to `capsula-alice` mic mute.
//! - Deliberately ignores `power*` keys: no power/reboot actions.

use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use zbus::{connection::Builder, Connection};

const DBUS_ADDRESS: &str = "unix:abstract=/tmp/dbus-session-0";
const HAL_DEST: &str = "ru.mts.SGiecHal";
const HAL_PATH: &str = "/ru/mts/OGiecHal";
const HAL_IFACE: &str = "ru.mts.IGiecHal";

const FIFO_RING: &str = "/tmp/ring.fifo";
const MUTE_FLAG: &str = "/var/tmp/giechal-mute-flag";
const MIC_CONTROL: &str = "/tmp/mic.control";
const MIC_STATUS: &str = "/tmp/mic.status";
const WAKE_TRIGGER: &str = "/tmp/wakeword.trigger";
const ALICE_CONTROL: &str = "/run/capsula-alice/control.sock";
const MIXER_CARD: &str = "0";
const MIXER_CONTROL: &str = "PCM_Airplay";

fn log(msg: &str) {
    println!("[marvin-hal] {msg}");
}

fn is_hal_muted() -> bool {
    std::path::Path::new(MUTE_FLAG).exists()
}

async fn call_hal(conn: &Connection, method: &str, params: Value) -> bool {
    let mut req = json!({"method": method});
    if !params.is_null() {
        req["params"] = params;
    }
    let payload = req.to_string();
    let result = conn
        .call_method(
            Some(HAL_DEST),
            HAL_PATH,
            Some(HAL_IFACE),
            "jsonMethod",
            &(payload.clone(),),
        )
        .await;
    match result {
        Ok(reply) => match reply.body().deserialize::<(String,)>() {
            Ok((body,)) => match serde_json::from_str::<Value>(&body) {
                Ok(v) if v.get("success").and_then(Value::as_bool) == Some(true) => true,
                Ok(v) => {
                    eprintln!(
                        "[marvin-hal] {method} failed: {}",
                        v.get("errorMessage").and_then(Value::as_str).unwrap_or("unknown")
                    );
                    false
                }
                Err(e) => {
                    eprintln!("[marvin-hal] {method} bad JSON response: {e}");
                    false
                }
            },
            Err(e) => {
                eprintln!("[marvin-hal] {method} bad D-Bus body: {e}");
                false
            }
        },
        Err(e) => {
            eprintln!("[marvin-hal] D-Bus call {method} failed: {e}");
            false
        }
    }
}

/// Maps VK ring_daemon FIFO commands onto giechalsrv LED patterns.
fn ring_to_hal(cmd: &str) -> Option<(&'static str, Value)> {
    match cmd.trim() {
        "off" | "idle" | "stop" => Some(("setLedState", json!({"ledState": "idle"}))),
        "wake" => Some(("setLedState", json!({"ledState": "preactivatingPhraseDetected"}))),
        "listen" => Some(("setLedState", json!({"ledState": "listening"}))),
        "think" => Some(("setLedState", json!({"ledState": "sentToServer"}))),
        "speak" => Some(("setLedState", json!({"ledState": "speaking"}))),
        // `bluetoothMusic` is rejected by giechalsrv unless Bluetooth mode is active;
        // our music plays over ALSA, so keep the normal idle ring during playback.
        "music" => Some(("setLedState", json!({"ledState": "idle"}))),
        "alert" => Some(("setLedState", json!({"ledState": "error"}))),
        "unmute" => Some(("setLedState", json!({"ledState": "idle"}))),
        // giechalsrv sets the mute pattern itself when /var/tmp/giechal-mute-flag exists.
        "mute" => None,
        other if other.starts_with("volume ") => {
            let v: u32 = other["volume ".len()..]
                .trim()
                .parse()
                .unwrap_or(50)
                .min(100);
            Some(("renderVolumeLevel", json!({"volumeLevel": v})))
        }
        // Night-light / weather / BT-pause ring commands have no Marvin LED equivalent.
        _ => None,
    }
}

fn read_alsa_volume() -> Option<u32> {
    let out = Command::new("amixer")
        .args(["-c", MIXER_CARD, "get", MIXER_CONTROL])
        .output()
        .ok()?;
    if !out.status.success() {
        eprintln!(
            "[marvin-hal] amixer get failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for tok in text.split_whitespace() {
        // amixer prints e.g. "[25%]" (not "25%").
        if let Some(num) = tok.strip_prefix('[').and_then(|t| t.strip_suffix("%]")) {
            if let Ok(v) = num.parse::<u32>() {
                return Some(v.min(100));
            }
        }
    }
    None
}

fn set_alsa_volume(vol: u32) {
    let pct = format!("{}%", vol.min(100));
    let _ = Command::new("amixer")
        .args(["-c", MIXER_CARD, "sset", MIXER_CONTROL, &pct])
        .status();
}

fn notify_alice_volume(vol: u32) {
    if let Ok(mut sock) = UnixStream::connect(ALICE_CONTROL) {
        let _ = writeln!(sock, "VOL|{vol}");
    }
}

async fn volume_step(conn: &Connection, delta: i32, last_hold: &Arc<Mutex<Instant>>) {
    let now = Instant::now();
    {
        let mut guard = last_hold.lock().unwrap();
        if now.duration_since(*guard) < Duration::from_millis(220) {
            return;
        }
        *guard = now;
    }
    let cur = read_alsa_volume().unwrap_or(20) as i32;
    let new_vol = (cur + delta).clamp(0, 100) as u32;
    if new_vol as i32 == cur {
        return;
    }
    set_alsa_volume(new_vol);
    notify_alice_volume(new_vol);
    call_hal(conn, "setVolumeLevel", json!({"volumeLevel": new_vol})).await;
    call_hal(conn, "renderVolumeLevel", json!({"volumeLevel": new_vol})).await;
    log(&format!("Volume: {cur}% -> {new_vol}%"));
}

fn write_file(path: &str, content: &str) {
    if let Err(e) = fs::write(path, content) {
        eprintln!("[marvin-hal] write {path} failed: {e}");
    }
}

/// Non-blocking write to the capsula-alice mic-control FIFO (never creates a regular
/// file and never blocks if capsula-alice is not running).
fn notify_mic_control(cmd: &str) {
    use std::os::unix::fs::OpenOptionsExt;
    match OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(MIC_CONTROL)
    {
        Ok(mut f) => {
            if let Err(e) = f.write_all(cmd.as_bytes()) {
                eprintln!("[marvin-hal] {MIC_CONTROL} write failed: {e}");
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) if e.raw_os_error() == Some(libc::ENXIO) => {}
        Err(e) => eprintln!("[marvin-hal] open {MIC_CONTROL} failed: {e}"),
    }
}

async fn handle_key_event(conn: &Connection, key: &str, last_hold: &Arc<Mutex<Instant>>) {
    match key {
        "addDown" | "addHold" => volume_step(conn, 5, last_hold).await,
        "reduceDown" | "reduceHold" => volume_step(conn, -5, last_hold).await,
        // Button action (network/BT key) -> ask Alice to listen, like the Mini touch button.
        "networkUp" => {
            if is_hal_muted() {
                log("networkUp ignored: HAL mute flag is set");
            } else {
                write_file(WAKE_TRIGGER, "1\n");
                log("networkUp -> local Alice wake trigger");
            }
        }
        "muteDown" | "muteUp" | "muteHold" => {
            // giechalsrv toggles /var/tmp/giechal-mute-flag and its mute LED pattern itself;
            // the mute watcher below syncs the flag to capsula-alice.
        }
        // No power actions (do not touch power/reboot/recovery).
        _ => {}
    }
}

fn spawn_ring_reader() -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::Builder::new()
        .name("marvin-hal-ring".into())
        .spawn(move || loop {
            // O_RDWR keeps the FIFO open without EOF when capsula-alice is not writing.
            let file = match OpenOptions::new().read(true).write(true).open(FIFO_RING) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("[marvin-hal] open {FIFO_RING} failed: {e}");
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };
            for line in BufReader::new(file).lines() {
                match line {
                    Ok(cmd) if !cmd.trim().is_empty() => {
                        if tx.send(cmd).is_err() {
                            return;
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        eprintln!("[marvin-hal] FIFO read error: {e}");
                        break;
                    }
                }
            }
        })
        .expect("spawn ring reader");
    rx
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    log("starting Marvin <-> giechalsrv HAL bridge");
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_else(|_| DBUS_ADDRESS.into());
    let conn = loop {
        match Builder::address(address.as_str()) {
            Ok(builder) => match builder.build().await {
                Ok(c) => break c,
                Err(e) => eprintln!("[marvin-hal] D-Bus connect failed: {e}; retrying"),
            },
            Err(e) => eprintln!("[marvin-hal] bad D-Bus address {address}: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    log(&format!("connected to giechalsrv session bus ({address})"));

    let last_hold = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));
    let last_led = Arc::new(Mutex::new(String::new()));
    let signal_conn = conn.clone();
    let volume_hold = last_hold.clone();

    // 1. jsonEvent signal stream (buttons, appStarted, battery)
    let proxy = zbus::Proxy::new(&conn, HAL_DEST, HAL_PATH, HAL_IFACE).await?;
    let mut events = proxy.receive_signal("jsonEvent").await?;
    tokio::spawn(async move {
        while let Some(sig) = events.next().await {
            let (payload,) = match sig.body().deserialize::<(String,)>() {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[marvin-hal] bad jsonEvent body: {e}");
                    continue;
                }
            };
            let ev: Value = match serde_json::from_str(&payload) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if ev.get("event").and_then(Value::as_str) != Some("keyPressed") {
                continue;
            }
            if let Some(key) = ev
                .get("params")
                .and_then(Value::as_array)
                .and_then(|p| p.first())
                .and_then(|p| p.get("key"))
                .and_then(Value::as_str)
            {
                log(&format!("keyPressed: {key}"));
                handle_key_event(&signal_conn, key, &volume_hold).await;
            }
        }
        eprintln!("[marvin-hal] jsonEvent stream closed; bridge exiting");
        std::process::exit(1);
    });

    // 2. Ring FIFO -> giechalsrv LED state
    let ring_rx = spawn_ring_reader();
    let ring_conn = conn.clone();
    let ring_led = last_led.clone();
    tokio::task::spawn_blocking(move || {
        for cmd in ring_rx {
            if is_hal_muted() {
                continue;
            }
            let Some((method, params)) = ring_to_hal(&cmd) else {
                continue;
            };
            if method == "setLedState" {
                let state = params["ledState"].as_str().unwrap_or_default().to_string();
                let mut guard = ring_led.lock().unwrap();
                if *guard == state {
                    continue;
                }
                *guard = state;
                drop(guard);
            }
            let rt = tokio::runtime::Handle::current();
            rt.block_on(call_hal(&ring_conn, method, params));
            log(&format!("ring '{}' -> {method}", cmd.trim()));
        }
    });

    // Optional test hook (only when MARVIN_HAL_TEST_EVENTS is set): read newline-separated
    // key names from that file and run them through the same key handler as jsonEvent.
    if let Ok(test_path) = std::env::var("MARVIN_HAL_TEST_EVENTS") {
        let test_conn = conn.clone();
        let test_hold = last_hold.clone();
        tokio::spawn(async move {
            let mut seen = 0usize;
            loop {
                if let Ok(content) = fs::read_to_string(&test_path) {
                    let lines: Vec<&str> = content.lines().collect();
                    for line in lines.iter().skip(seen) {
                        let key = line.trim();
                        if !key.is_empty() {
                            log(&format!("TEST keyPressed: {key}"));
                            handle_key_event(&test_conn, key, &test_hold).await;
                        }
                    }
                    seen = lines.len();
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }

    // 3. giechalsrv mute flag -> capsula-alice mic mute
    let mut last_muted = is_hal_muted();
    loop {
        let muted = is_hal_muted();
        if muted != last_muted {
            last_muted = muted;
            let cmd = if muted { "mute\n" } else { "unmute\n" };
            notify_mic_control(cmd);
            if !muted {
                // giechalsrv returns to its own idle pattern on unmute.
                *last_led.lock().unwrap() = String::new();
            }
            log(&format!(
                "HAL mute flag -> {} (mic.status={})",
                if muted { "MUTE" } else { "UNMUTE" },
                fs::read_to_string(MIC_STATUS).unwrap_or_default().trim()
            ));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
