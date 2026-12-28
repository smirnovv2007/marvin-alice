# Marvin port (stages 1–2: ALSA audio + giechalsrv HAL bridge)

Target: MTS Marvin (Amlogic AXG, aarch64, Buildroot 2017.02, glibc 2.23, systemd 232).

## Stage 1 — ALSA audio backend
- No PulseAudio: capture via `arecord` (`plughw:0,3` PDM by default), playback via
  `aplay`, volume via `amixer -c 0 sset PCM_Airplay`.
- Launcher detects PulseAudio vs ALSA automatically; VK Capsule behavior unchanged.
- `wakewordd` source has an ALSA capture fallback when no PulseAudio socket exists
  (no `parec` shim; defaults to `plughw:0,3`, override `WAKEWORD_ALSA_DEVICE`).
- `capsula-alice` starts muted if `/var/tmp/giechal-mute-flag` exists (sync with
  `giechalsrv`), and parses `amixer` `[NN%]` volume tokens correctly.

### Mic (confirmed on device)
- `hw:0,3` = PDM-dummy (`pcmC0D3c`) — works, 16 kHz mono S16_LE. **Default.**
- `hw:0,2` = TDM-C npca110-voice (`pcmC0D2c`) — rejected mono 16k in test.

## Wakeword on Marvin (glibc 2.23) — IMPORTANT
`libc_ww.so` requires `GLIBC_2.27/2.29`, while Marvin ships glibc 2.23.
**Workaround (no system libs replaced):** side-install Debian bullseye glibc 2.31
under `/data/local/glibc29/` and run the built `wakewordd` via that loader.

```sh
# one-time on device: /data/local/glibc29/lib contains
# ld-2.31.so, ld-linux-aarch64.so.1, libc-2.31.so, libc.so.6, libm-2.31.so,
# libm.so.6, libpthread-2.31.so, libpthread.so.0, libdl-2.31.so, libdl.so.2,
# librt-2.31.so, librt.so.1 (from libc6_2.31-13+deb11u11_arm64)
cat > /data/local/glibc29/run-with-glibc29.sh <<'SH'
#!/bin/sh
GLIBC29=/data/local/glibc29/lib
exec "$GLIBC29/ld-linux-aarch64.so.1" --library-path "$GLIBC29:/lib:/usr/lib" "$@"
SH
chmod +x /data/local/glibc29/run-with-glibc29.sh

# /usr/lib/libc_ww.so and /usr/lib/alisa.tflite (hardcoded paths in stock wakewordd)
# are symlinks to /data/local/tmp/* on the test device; OTA installs real files there.
WAKEWORD_ALSA_DEVICE=plughw:0,3 \
  /data/local/glibc29/run-with-glibc29.sh /usr/bin/wakewordd
```

Verified on device: `Capture: exec arecord -q -D plughw:0,3 ...`,
`max probability over 5s: 0.0xx`, no crash or stream interruption.

## Stage 2 — `marvin-hal` bridge (buttons / LED / mute sync)

`giechalsrv` stays alive as the hardware HAL (keys, LED ring, battery, watchdog).
`smartspeaker*` and `bleServer` are NOT restarted or disabled by our code.
`marvin-hal` (`src/bin/marvin-hal.rs`, static aarch64 musl) connects directly to
`unix:abstract=/tmp/dbus-session-0`, dest `ru.mts.SGiecHal`, path `/ru/mts/OGiecHal`,
interface `ru.mts.IGiecHal`.

Daemon responsibilities:
1. **LED ring**: reads `/tmp/ring.fifo` (same FIFO as `ring_daemon` on VK) and maps
   `capsula-alice` ring commands to `jsonMethod`:

   | ring command | `giechalsrv` call |
   |---|---|
   | `off` / `idle` / `stop` / `unmute` / `music` | `setLedState idle` |
   | `wake` | `setLedState preactivatingPhraseDetected` |
   | `listen` | `setLedState listening` |
   | `think` | `setLedState sentToServer` |
   | `speak` | `setLedState speaking` |
   | `alert` | `setLedState error` |
   | `volume <0..100>` | `renderVolumeLevel` |
   | `mute`, `night_*`, `weather *`, `pause` | ignored (HAL owns mute; no night light) |

   Duplicate consecutive `setLedState` calls are suppressed. While
   `/var/tmp/giechal-mute-flag` exists, LED calls are skipped so the HAL's mute
   pattern stays authoritative.
2. **Buttons** (`jsonEvent` → `keyPressed`):
   - `addDown` / `addHold`: +5% ALSA `PCM_Airplay` + `VOL|<n>` to Alice IPC
     (`/run/capsula-alice/control.sock`) + `setVolumeLevel` / `renderVolumeLevel`.
   - `reduceDown` / `reduceHold`: −5% (same path).
   - `networkUp`: writes `"1\n"` to `/tmp/wakeword.trigger` (manual Alice activation,
     equivalent of the Mini action button), skipped when HAL mute flag is set.
   - `mute*`: no direct action; giechalsrv toggles `/var/tmp/giechal-mute-flag` and
     its mute LED pattern itself.
   - `power*`: **ignored** — no power/reboot actions.
   - Hold events are throttled to 220 ms.
3. **Mute sync**: polls `/var/tmp/giechal-mute-flag` and writes `mute`/`unmute` to
   `/tmp/mic.control` (non-blocking, never creates a regular file). Hardware mic
   mute is enforced in software by `capsula-alice` (`MIC_MUTED`), because Marvin's
   ALSA mixer has no capture mute control.

### Launcher integration
`ota/assets/capsula-alice-launcher.sh` starts `/usr/bin/marvin-hal` **instead of**
`/usr/bin/ring_daemon` when ALSA backend + `@/tmp/dbus-session-0` +
`/usr/bin/marvin-hal` are present; VK behavior is unchanged. `wakewordd` is
launched via the glibc29 wrapper when `/data/local/glibc29/run-with-glibc29.sh`
exists. OTA manifests (`ota/manifest*.json|txt`, version `20261228.1`) include
`/usr/bin/marvin-hal`.

### Safe manual test (no system files / no autostart)
```sh
[ -p /tmp/ring.fifo ] || mkfifo /tmp/ring.fifo
[ -p /tmp/mic.control ] || { rm -f /tmp/mic.control; mkfifo /tmp/mic.control; }
/data/local/tmp/marvin-hal >/tmp/marvin-hal.log 2>&1 </dev/null &

# LED ring
for c in listen think speak "volume 45" off; do echo "$c" > /tmp/ring.fifo; done
tail -n 30 /var/log/giechalsrv.log     # Set new pattern / renderVolumeLevel

# mute sync (giechalsrv toggles this flag on physical mute button)
touch /var/tmp/giechal-mute-flag; sleep 0.4; cat /tmp/mic.events
rm -f /var/tmp/giechal-mute-flag
```

Button handling was verified with the optional `MARVIN_HAL_TEST_EVENTS` test hook
(feeds key names into the same handler as `jsonEvent`; inactive unless env is set):
`addDown` 20→25→30%, `reduceDown` 30→25→20%, `networkUp` → `/tmp/wakeword.trigger`,
mute flag → `mute`/`unmute` on `/tmp/mic.control`.

## Notes / risks
- Do NOT touch `recovery.swu`, `system_a/b` or signed content. Install under `/data`
  (or `/usr` with backups); see `README_rootfs_and_flash_RU.md` §8.
- `giechalsrv` must remain running (LED/keys/watchdog HAL) and must stay patched
  (recovery checks disabled, SHA `b1abbd6d...`).
- `/usr/lib/libc_ww.so` and `/usr/lib/alisa.tflite` on the test device are symlinks
  into `/data/local/tmp` (removable; OTA replaces them with real files).
- The glibc29 side-install is isolated under `/data/local/glibc29/`; system glibc
  2.23 is untouched.
