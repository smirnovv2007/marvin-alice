# Marvin deploy (stage 1 - audio port)

Target: MTS Marvin (Amlogic AXG, aarch64, Buildroot 2017.02, glibc 2.23, systemd 232).

## What this stage changes
- ALSA backend (no PulseAudio): capture via `arecord` (`plughw:0,3` PDM by default),
  playback via `aplay`, volume via `amixer -c 0 sset PCM_Airplay`.
- Launcher detects PulseAudio vs ALSA automatically.
- `wakewordd` source is **unchanged from upstream** (user requested revert).

## Mic (confirmed on device)
- `hw:0,3` = PDM-dummy (`pcmC0D3c`) — works, 16kHz mono S16_LE. **Default.**
- `hw:0,2` = TDM-C npca110-voice (`pcmC0D2c`) — rejected mono 16k in test.

## Wakeword on Marvin (glibc 2.23) — IMPORTANT

Stock `wakewordd` + `libc_ww.so` + `alisa.tflite` are vendor aarch64 glibc binaries.
`libc_ww.so` requires `GLIBC_2.27/2.29`, but Marvin ships glibc 2.23, so it cannot
run on the stock system loader.

**Workaround (no system libs touched):** side-install glibc 2.31 aarch64 under
`/data/local/glibc29/` and run stock binaries via that loader.

### Install (one-time, on device)

```sh
# 1) glibc 2.31 (Debian bullseye libc6 2.31-13+deb11u11_arm64)
mkdir -p /data/local/glibc29/lib /data/local/glibc29/bin
# copy ld-2.31.so, ld-linux-aarch64.so.1, libc-2.31.so, libc.so.6,
#      libm-2.31.so, libm.so.6, libpthread-2.31.so, libpthread.so.0,
#      libdl-2.31.so, libdl.so.2, librt-2.31.so, librt.so.1
# into /data/local/glibc29/lib/

# 2) wrapper
cat > /data/local/glibc29/run-with-glibc29.sh <<'SH'
#!/bin/sh
GLIBC29=/data/local/glibc29/lib
exec "$GLIBC29/ld-linux-aarch64.so.1" --library-path "$GLIBC29:/lib:/usr/lib" "$@"
SH
chmod +x /data/local/glibc29/run-with-glibc29.sh

# 3) parec -> ALSA shim (stock wakewordd hardcodes parec capture)
cat > /data/local/glibc29/bin/parec <<'SH'
#!/bin/sh
DEV="${WAKEWORD_ALSA_DEVICE:-plughw:0,3}"
exec arecord -q -D "$DEV" -r 16000 -c 1 -f S16_LE -t raw --period-size=160 --buffer-size=1600
SH
chmod +x /data/local/glibc29/bin/parec

# 4) model/lib at paths hardcoded by stock wakewordd
ln -s /data/local/tmp/libc_ww.so /usr/lib/libc_ww.so
ln -s /data/local/tmp/alisa.tflite /usr/lib/alisa.tflite
# (remove these symlinks to roll back)
```

### Run wakewordd (Marvin)

```sh
PATH=/data/local/glibc29/bin:$PATH WAKEWORD_ALSA_DEVICE=plughw:0,3 \
  /data/local/glibc29/run-with-glibc29.sh /data/local/tmp/wakewordd-stock
```

Verified on device: wakewordd starts, reads PDM mic via ALSA shim, reports
`max probability over 5s: 0.0xx` (no crash, no stream interruption).

## Safe manual test (capsula-alice, no autostart)

```sh
chmod +x /data/local/tmp/capsula-alice
AUDIO_BACKEND=alsa MARVIN_ALSA_CAPTURE_DEVICE=plughw:0,3 MARVIN_ALSA_PLAYBACK_DEVICE=default \
  /data/local/tmp/capsula-alice
```

## Notes / risks
- Do NOT touch recovery/system_a/b partitions. Install only under /data (or /usr with backups).
- giechalsrv must remain running (LED/keys/watchdog HAL).
- `/usr/lib/libc_ww.so` and `/usr/lib/alisa.tflite` are symlinks into /data (removable).
- The glibc29 side-install is isolated under `/data/local/glibc29/`; system glibc 2.23 untouched.
