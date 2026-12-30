# Changelog

## 0.6.0 — 2026-12-30

Safer saving, accurate free-space checks, a smoother limiter and more command-line options.

### New
- CLI `render --look` applies a colour look, and `render --rotate NAME=DEGREES` turns a clip clockwise.
- Public `VERSION` constant for host diagnostics and cache keys.

### Fixed
- Cancelling while encoders are being detected now reports `cancelled` instead of `encoder_unavailable`.
- Saving never replaces a file that appears at the destination during a render, and works on file systems without hard links or exclusive renames, such as exFAT.
- The free-space check no longer asks for twice the movie size when the work folder and destination share a volume, and it recognises separate volumes that share one pool of free space.
- The peak limiter ramps its gain down over the 5 ms look-ahead instead of dropping it in one step. Soundtracks that need only a plain gain are no longer limited near the ceiling.
- Intermediate soundtrack files are deleted as soon as they are used. They could keep several gigabytes occupied during long renders.
- `preview::thumbnail` falls back to the first frame when the requested moment lies after the end of the picture, and failed previews no longer leave partial files behind.
- CLI `--trim` with a name that matches no clip is now an error instead of being ignored.

### Updated
- Every Rust dependency is at its latest compatible release, including `walkdir` 3.

### Compatibility
- Project JSON and the Rust API are unchanged. Normalised soundtracks that need limiting differ slightly from 0.5.0.

## 0.5.0 — 2026-12-13

Shared color-grading looks, proxy compatibility improvements and updated dependencies.

### New
- Public `look::Look` (`none`, `warm_film`, `golden_hour`, `cinema`, `vintage_tape`, `vivid`, `noir`, `soft_glow`, `festive`) and optional `Project.look` (defaults to `none` for backward-compatible Project JSON).
- Public `compositor::apply_look` (and `look::apply_packed`) applies the exact same color matrix and radial vignette to packed RGBA/BGRA frames as the desktop YUV420p renderer.

### Fixed
- `preview::proxy` now forces `format=yuv420p`, writes BT.709 color metadata and `-tag:v avc1`, avoids duplicate `-g` GOP arguments, and passes explicit HDR input transfer/matrix/primaries to `zscale` when tone-mapping HDR clips — fixing playback on macOS AVFoundation for 10-bit, HDR, and non-4:2:0 sources.

### Updated
- Updated Rust crate dependencies to their latest compatible versions.

### Rust API migration
- `Project` adds `look: Look`; add `look: Look::None` to existing struct literals. Existing Project JSON without `look` deserializes as `Look::None`.

## 0.4.0 — 2026-10-08

Shared rendering and soundtrack APIs for hosts that use native media codecs.

### New
- Public `audio` APIs mix decoded stereo 48 kHz float PCM, apply bounded clip levelling, equal-power overlaps and cut micro-fades, and normalize the complete soundtrack with EBU R128 measurement and a true-peak limiter. Processing streams from files, supports cancellation, and writes verified float WAV/RF64 output atomically.
- Public `compositor::blend` accepts opaque packed RGBA or BGRA frames and uses the same transition algorithms as the process renderer.
- Title templates support named caller-bound image layers, with cached cover/contain fitting. The process renderer supplies the first trimmed video frame to the `first_clip` slot.
- Optional `Clip.rotation` applies an additional clockwise multiple of 90 degrees after automatic source orientation. Planning, thumbnails, filmstrips, proxies and title pictures share this orientation rule.
- Public `encoders::video_bitrate_kbps` exposes the same encoding policy to native hosts.

### Changed
- Desktop soundtrack normalization now uses the same Rust PCM implementation as in-process hosts; FFmpeg decodes the inputs and encodes the finished soundtrack instead of applying its separate `loudnorm` filter.
- Standard 720p, 1080p and 2160p presets use explicit bitrate budgets, including portrait layouts; arbitrary canvases retain pixel-count scaling.

### Fixed
- Explicit encoder identifiers take precedence over codec aliases, so selecting the Media Foundation software path does not select its hardware variant.
- Variable fallback fonts honor the requested text weight.

### Rust API migration
- `Clip` adds `rotation`; prefer `Clip::new(path)` or add `rotation: 0` to existing struct literals.
- `VideoInfo` adds `manual_rotation`; add `manual_rotation: 0` to existing literals.
- `SegmentSource::Clip` adds `rotation`; update exhaustive field patterns or use `..` for fields the caller does not need.
- Existing Project and media JSON without the added rotation fields still deserialize with zero rotation. The crate remains GPL-3.0-only.

## 0.3.0 — 2026-10-06

A rewrite of the Rust tool as a library plus CLI.

### Licence
- The project is now licensed under **GPL-3.0-only** (previously BSD 2-Clause).

### New
- A library crate (`ffmpeg_video_processor`) with a JSON project format, typed events, stable error codes and cancellation.
- A frame-exact timeline renderer with one encoding pass. It uses hardware and OS encoders where available: VideoToolbox, NVENC, Quick Sync, AMF and Media Foundation, plus x264 and OpenH264.
- Transitions: cut, crossfade, fade to black or white, slide, wipe, zoom, blur dissolve, tape rewind, mix.
- Animated title intros from built-in or custom templates (`clean`, `cinematic`, `retro`).
- Two-pass EBU R128 loudness normalisation (`loudnorm` measure, then linear normalise) and per-clip levelling.
- Trimming, watermarks, presets (4K, 1080p, 720p, vertical 9:16, custom) and automatic frame rate.
- Deinterlacing, anamorphic pixel-aspect correction, HDR (HLG/PQ) tone-mapping and BT.709 colour tagging.
- Recursive folder scans that skip hidden files, AppleDouble files and camera sidecars, with photos, audio-only and broken files reported. Clips are ordered by recording time.
- Output verification before files are moved into place, and existing files are never overwritten.
- Preview helpers: thumbnails, filmstrips and scrub-friendly proxies.
- CLI commands `render`, `scan`, `probe`, `encoders`, `templates`, `thumbnail`, `filmstrip` and `proxy`, plus `--json` event output and `--dry-run`. There is a new full-screen progress view.
- Inherited-file-descriptor input access for sandboxed hosts.

### Fixed
- Inputs sharing a name stem (`clip.mov`, `clip.mp4`) silently dropped one video.
- Rotation was read from the legacy `rotate` tag that modern FFmpeg no longer writes; 180° clips could come out upside down.
- The blurred background used `boxblur`, which LGPL FFmpeg builds do not have.
- Clips were ordered byte-wise (`clip10` before `clip2`).
- Two or three lossy re-encodes per clip.
- The crop step never ran and assumed 16:9.
- A clip whose audio step failed to probe was deleted without notice.
- Partial files from interrupted runs were treated as finished.
- Stream duration `N/A` became 0 instead of using the container duration.
- The disk-space check looked at the wrong volume.
- Audio and video lengths were never equalised per clip, so A/V drift accumulated.
- No deinterlacing, pixel-aspect handling or HDR tone-mapping; no colour tags.
- Cover art could be picked as the video stream; `r_frame_rate` was used for variable-frame-rate footage.
- Every output was forced to 25 fps.
- Only six extensions and one folder level were searched, and an AppleDouble file aborted the whole run.
- No progress inside a file and no cancellation; the TUI tracked any process named "ffmpeg".
- Options that did nothing: `--jobs`, checkpoints and resume, several config keys, `--verbose`.
- Encoder options only worked with libx264.
- Intermediate files were written into the user's output folder.
- `Cargo.toml` and `LICENSE` disagreed, the README's Rust version was wrong, and the Dockerfile could not build.

### Removed
- The `resume` and `config` commands, the TOML configuration file and the checkpoint state. None of them worked. Use `--project` files instead.
- Dependencies `tokio`, `anyhow`, `toml`, `dirs`, `lazy_static`, `atty`, `sysinfo`, `regex`, `tracing-appender` and `mockall`.

### Updated
- Rust 1.99, edition 2024, and every dependency at its latest release.
