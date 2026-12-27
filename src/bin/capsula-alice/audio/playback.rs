use std::{
    io::Write,
    process::{Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
};

use crate::config::{alsa_playback_device, find_pulse_socket, use_pulseaudio};
use crate::state::now_ms;

// ---------------------------------------------------------------------------
// 4. Audio Output (PulseAudio master sink on VK Capsule, ALSA on Marvin)
// ---------------------------------------------------------------------------
pub(crate) static PLAYBACK_PID: AtomicU32 = AtomicU32::new(0);
/// Момент, когда фоновый плеер реально закончил играть (0 = ещё играет).
pub(crate) static PLAYBACK_DONE_AT_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub(crate) fn speech_still_playing() -> bool {
    PLAYBACK_PID.load(Ordering::SeqCst) > 0
}

pub(crate) fn stop_speech() {
    let pid = PLAYBACK_PID.swap(0, Ordering::SeqCst);
    if pid > 0 {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
    }
    PLAYBACK_DONE_AT_MS.store(now_ms(), Ordering::SeqCst);
}

/// Общий стример PCM в вывод. Возвращает Sender — пишем чанки по мере прихода.
/// Плеер живёт в отдельном потоке, поэтому главный цикл НЕ блокируется.
pub(crate) fn spawn_speech_stream(sample_rate: u32) -> Option<std::sync::mpsc::Sender<Vec<u8>>> {
    stop_speech();

    let mut cmd = if use_pulseaudio() {
        let mut c = Command::new("pacat");
        c.args([
            "--playback",
            "--device=master",
            &format!("--rate={sample_rate}"),
            "--channels=1",
            "--format=s16le",
            "--latency-msec=40",
        ]);
        if let Some(ref s) = find_pulse_socket() {
            c.env("PULSE_SERVER", format!("unix:{s}"));
        }
        c
    } else {
        let dev = alsa_playback_device();
        let mut c = Command::new("aplay");
        c.args([
            "-q",
            "-D",
            &dev,
            "-r",
            &sample_rate.to_string(),
            "-c",
            "1",
            "-f",
            "S16_LE",
            "-t",
            "raw",
        ]);
        c
    };

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().ok()?;
    let pid = child.id();
    PLAYBACK_PID.store(pid, Ordering::SeqCst);
    PLAYBACK_DONE_AT_MS.store(0, Ordering::SeqCst);
    let mut stdin = child.stdin.take()?;

    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        while let Ok(chunk) = rx.recv() {
            if stdin.write_all(&chunk).is_err() {
                break;
            }
            let _ = stdin.flush();
        }
        drop(stdin);
        let _ = child.wait();
        PLAYBACK_DONE_AT_MS.store(now_ms(), Ordering::SeqCst);
        let _ = PLAYBACK_PID.compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst);
    });

    let backend = if use_pulseaudio() { "pacat" } else { "aplay" };
    println!("[TTS] Потоковое воспроизведение запущено ({backend} PID={pid})");
    Some(tx)
}

pub(crate) fn pcm_duration(bytes: usize, sample_rate: u32) -> std::time::Duration {
    if sample_rate == 0 {
        return std::time::Duration::ZERO;
    }
    std::time::Duration::from_secs_f32((bytes as f32) / ((sample_rate as f32) * 2.0))
}
