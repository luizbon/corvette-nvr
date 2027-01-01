# Corvette NVR roadmap

**Goal:** replace Frigate on the owner's cameras. Full Frigate feature parity is
not the goal. Decided 2026-12-27; the [handoff](handoff.md) tracks current work
and the [matrix](requirements/traceability-matrix.md) defines each requirement.

## Decisions

- **The old host does not have to run detection.** Recording, live view and
  playback must work there. Object detection can run on faster hardware.
- **Home Assistant handles external motion.** Use selected sensor states over
  MQTT instead of adding ONVIF subscriptions or vendor adapters to Corvette.
  Recording and built-in motion must still work without HA or a broker.
- **A native C/C++ inference engine is acceptable** if it is measured to be
  better, isolated behind a small adapter, pinned, and shipped with the release.
  The core stays Rust, and `unsafe` stays denied in core crates.

## What works today

As of v0.2.0-alpha.24:

| Area | State |
| --- | --- |
| Recording, live view, RTSP restream, accounts, privacy holds | Stable; the pilot runs v0.1.5 beside Frigate |
| Motion, zones, tracking, object history, snapshots | Preview; field-tested on public fixtures only |
| Retention by activity | Works for shared and separate record/detect streams ([#209](https://github.com/luizbon/corvette-nvr/pull/209)); real-camera comparison pending |
| Watching recordings | Preview ([#219](https://github.com/luizbon/corvette-nvr/pull/219)): pick a camera and time, play and seek; field test pending |
| Alerts and review | Missing: nothing in `serve` sets `has_alert`, so `alerts_days` has no effect |
| Detection speed | Too slow on the old host: 8–9 s per inference at half a CPU ([#170](https://github.com/luizbon/corvette-nvr/issues/170)) |

## Order of work

Each step ends with something a user can do. Work on one PR at a time.

1. **Finish #191.** #209 is merged; compare the stored retention tiers on real
   cameras with separate record and detect streams.
2. **Watch a recording** (`REQ-REC-008`, M2). Pick a camera and time, play and
   seek. This needs neither detection nor decoding, so it can ship to stable.
3. **Keep motion footage longer without decoding** (`REQ-ING-007`, #216, M2).
   Bring forward only the [motion publisher and receiver](home-assistant.md#external-motion-m2)
   from #148 and #89. Check existing HA sensors for distinct recorder channels
   and standalone cameras. Prove interval retention with `decode: false` and
   uninterrupted recording during HA or broker loss. Detector wake-up is later.
4. **Choose the detection engine** (`REQ-DET-007`, M2). Compare `tract`, LiteRT
   and ONNX Runtime before changing `serve`. Settles #170 and the rest of #193.
5. **See an event** (`REQ-REV-001`, `REQ-REV-002`, `REQ-REV-003`, `REQ-UI-004`,
   M3). A person enters a zone, an alert appears, and its clip and snapshot open.
   Build on fixtures if step 4 is still open.
6. **Act on an event** (`REQ-INT-003`, `REQ-INT-001`, `REQ-REC-005`, M3).
   Notifications, MQTT events and clip export.
7. **Rely on it daily** (M4). Configuration reload, metrics, stronger login,
   audit log, performance limits, fuzzing, and cleanup of orphaned files.
8. **Replace Frigate on one camera** (M4). Run both side by side, compare missed
   events and recording gaps, then expand camera by camera. Changing Frigate
   itself needs the owner's explicit approval.

### Engine evidence so far

One quick test on an Apple M3 Pro with the pinned `mobilenet.tflite` and the
public portrait gave these warm medians: `tract` about 273 ms; LiteRT on one thread
8.7 ms with built-in kernels and 26.3 ms with its default XNNPACK delegate.
Detections were not compared, and nothing was tested on x86 or the old host.
This justifies step 4; it does not select an engine.

## Not planned now

M5–M8 stay in the matrix so the ideas are not lost, but no work is scheduled.
M8 now also holds hardware decode beyond current VA-API, GPU and NPU inference,
more model families, WebRTC and talkback, Birdseye, previews, cases, motion
search, profiles, setup and settings screens, and the rest of the Home Assistant companion.

Pull an item forward only when the owner needs it and has the hardware to test
it. Previews should ship a user-visible outcome; put diagnostics in the next one.
