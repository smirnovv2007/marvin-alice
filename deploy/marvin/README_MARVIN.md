# Marvin deploy (stage 1 - audio port)

Target: MTS Marvin (Amlogic AXG, aarch64, Buildroot 2017.02, systemd 232).

## What this stage changes
- ALSA backend (no PulseAudio): capture via `arecord` (`plughw:0,3` PDM by default),
  playback via `aplay`, volume via `amixer -c 0 sset PCM_Airplay`.
- `wakewordd` can capture from ALSA (auto-detects `/proc/asound/card0/pcm3c/info`)
  or use `WAKEWORD_CAPTURE_CMD` / `WAKEWORD_ALSA_DEVICE`.
- Launcher detects PulseAudio vs ALSA automatically.

## Safe manual test (no autostart install, no system files overwritten)
Copy only to /data/local/tmp and run in foreground after stopping stock voice services you own:

```sh
# on Marvin (after copying binaries)
chmod +x /data/local/tmp/capsula-alice /data/local/tmp/wakewordd /data/local/tmp/capsula-alice-launcher.sh
AUDIO_BACKEND=alsa WAKEWORD_ALSA_DEVICE=plughw:0,3 MARVIN_ALSA_CAPTURE_DEVICE=plughw:0,3   /data/local/tmp/capsula-alice-launcher.sh
```

## Notes / risks
- Confirm which capture node is the real mic (PDM `hw:0,3` vs TDM-C `hw:0,2`) by a short recording.
- Do NOT touch recovery/system_a/b partitions. Install only under /data or /usr with backups.
- giechalsrv must remain running (LED/keys/watchdog HAL).
