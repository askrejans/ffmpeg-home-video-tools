//! Rendering a [`Project`] to a finished MP4.

mod audio;
mod decode;
pub(crate) mod filters;
mod intro;
mod verify;
mod video;

pub use audio::LoudnessReport;

use crate::encoders::{select_audio_encoder, select_video_encoder, video_bitrate_kbps};
use crate::error::{Error, Result};
use crate::events::{CancelToken, Event, EventSink, Stage, warning};
use crate::frame::Stamp;
use crate::plan::{RenderPlan, SegmentSource, plan};
use crate::probe::{MediaInfo, probe};
use crate::project::Project;
use crate::titles::{TitleRenderer, TitleTemplate};
use crate::tools::FfmpegTools;
use rayon::prelude::*;
use serde::Serialize;
use std::fs::File;
use std::path::{Path, PathBuf};

/// Runtime options that are not part of the movie description.
#[derive(Debug, Clone, Default)]
pub struct RenderOptions {
    /// Where to create the job's temporary folder (default: the system
    /// temporary directory). The folder is removed afterwards.
    pub work_dir: Option<PathBuf>,
    /// Keep the temporary folder for debugging.
    pub keep_work_dir: bool,
    /// Decode in software only.
    pub no_hardware_decode: bool,
    /// Render only the intro (title preview). Still needs at least one clip
    /// for templates with a footage background.
    pub intro_only: bool,
}

/// What a finished render produced.
#[derive(Debug, Clone, Serialize)]
pub struct RenderOutcome {
    pub output: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u64,
    pub duration_seconds: f64,
    pub size_bytes: u64,
    pub video_encoder: String,
    pub audio_encoder: String,
    pub loudness: Option<LoudnessReport>,
    /// Warnings that were also emitted as events.
    pub warnings: Vec<Event>,
}

/// Load an intro template by built-in name or directory path.
pub fn load_template(name: &str) -> Result<TitleTemplate> {
    if TitleTemplate::builtin_names().contains(&name) {
        TitleTemplate::builtin(name)
    } else {
        TitleTemplate::load(Path::new(name))
    }
}

/// Probe every clip of a project (in parallel, in order).
pub fn probe_project(
    tools: &FfmpegTools,
    project: &Project,
    cancel: &CancelToken,
) -> Result<Vec<MediaInfo>> {
    project
        .clips
        .par_iter()
        .map(|clip| probe(tools, &clip.path, cancel))
        .collect()
}

/// Render a project. Progress, warnings and completion are reported through
/// `events`; cancelling `cancel` stops the job and removes its files.
pub fn render(
    tools: &FfmpegTools,
    project: &Project,
    options: &RenderOptions,
    events: EventSink,
    cancel: &CancelToken,
) -> Result<RenderOutcome> {
    project.validate()?;
    events(Event::Stage {
        stage: Stage::Preparing,
    });
    let media = probe_project(tools, project, cancel)?;
    render_probed(tools, project, &media, options, events, cancel)
}

/// [`render`] for callers that already probed the clips (`media[i]`
/// describes `project.clips[i]`).
pub fn render_probed(
    tools: &FfmpegTools,
    project: &Project,
    media: &[MediaInfo],
    options: &RenderOptions,
    events: EventSink,
    cancel: &CancelToken,
) -> Result<RenderOutcome> {
    project.validate()?;
    let mut warnings = Vec::new();
    let mut warn = |event: Event, events: &mut dyn FnMut(Event)| {
        warnings.push(event.clone());
        events(event);
    };
    let template = project
        .intro
        .as_ref()
        .map(|i| load_template(&i.template))
        .transpose()?;
    let mut plan = plan(project, media, template.as_ref().map(|t| t.duration()))?;
    if options.intro_only {
        if template.is_none() {
            return Err(Error::InvalidProject(
                "an intro-only render needs an intro".into(),
            ));
        }
        plan.segments.truncate(1);
        plan.joins.clear();
        plan.total_frames = plan.segments[0].frames;
        plan.warnings.clear();
    }
    for w in &plan.warnings {
        warn(warning(w.code, w.message.clone(), w.clip), &mut *events);
    }
    let tonemap = tools.has_filter("zscale") && tools.has_filter("tonemap");
    for (i, m) in media.iter().enumerate() {
        if m.video.as_ref().is_some_and(|v| v.hdr.is_some()) && !tonemap {
            warn(
                warning(
                    "hdr_not_tonemapped",
                    format!(
                        "{} is HDR but this FFmpeg cannot tone-map it; colours may look pale",
                        m.path.display()
                    ),
                    Some(i),
                ),
                &mut *events,
            );
        }
        if m.audio_streams > 1 {
            warn(
                warning(
                    "several_audio_tracks",
                    format!(
                        "{} has several audio tracks; using the main one",
                        m.path.display()
                    ),
                    Some(i),
                ),
                &mut *events,
            );
        }
    }
    cancel.check()?;

    let video_encoder = select_video_encoder(
        tools,
        plan.width,
        plan.height,
        project.output.encoder.as_deref(),
        cancel,
    )?;
    let audio_encoder = select_audio_encoder(tools, cancel)?;
    let base = options.work_dir.clone().unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&base)
        .map_err(|e| Error::io(format!("creating {}", base.display()), e))?;
    let destination = destination_path(&project.output.path, project.output.overwrite)?;
    check_space(&plan, project, &base, &destination)?;
    let work = tempfile::Builder::new()
        .prefix("fvp-render-")
        .tempdir_in(&base)
        .map_err(|e| Error::io(format!("creating a work folder in {}", base.display()), e))?;

    let stamp = project
        .watermark
        .as_ref()
        .map(|wm| Stamp::new(&wm.image, plan.width, plan.height, wm))
        .transpose()?;
    let intro = match (&project.intro, &template) {
        (Some(intro), Some(template)) => {
            let renderer =
                TitleRenderer::new(template, &intro.fields, plan.width, plan.height, plan.fps)?;
            let first_clip = plan.segments.iter().find_map(|s| match &s.source {
                SegmentSource::Clip { media, start, .. } => Some((&**media, *start)),
                SegmentSource::Intro => None,
            });
            let fallback_media = media
                .first()
                .map(|m| m.with_rotation(project.clips[0].rotation))
                .transpose()?;
            let first_clip = first_clip.or_else(|| {
                fallback_media
                    .as_ref()
                    .map(|m| (m, project.clips[0].trim.map_or(0.0, |t| t.start)))
            });
            Some(intro::IntroSource::new(
                renderer,
                template.background(),
                first_clip,
                plan.width,
                plan.height,
                plan.fps,
                tonemap,
                !options.no_hardware_decode,
            ))
        }
        _ => None,
    };

    // Audio first: it is quick and the video encoder muxes it.
    events(Event::Stage {
        stage: Stage::Audio,
    });
    let sound = template.as_ref().and_then(|t| t.sound());
    let (audio_path, loudness) = audio::render_audio(
        &audio::AudioJob {
            tools,
            plan: &plan,
            options: &project.audio,
            intro_sound: sound.as_deref(),
            work: work.path(),
            codec: &audio_encoder,
            cancel,
        },
        &mut *events,
    )?;

    events(Event::Stage {
        stage: Stage::Video,
    });
    let rendered = work.path().join("movie.mp4");
    let summaries = video::render_video(
        &video::VideoJob {
            tools,
            plan: &plan,
            encoder: &video_encoder,
            quality: project.output.quality,
            audio: &audio_path,
            output: &rendered,
            title: project.output.title.as_deref(),
            stamp: stamp.as_ref(),
            intro: intro.as_ref(),
            look: project.look,
            tonemap,
            hardware_decode: !options.no_hardware_decode,
            cancel,
        },
        &mut *events,
    )?;
    for (segment, summary) in summaries {
        let clip = plan.segments[segment].clip_index();
        if summary.padded > 1 || summary.truncated {
            let name = clip
                .map(|c| project.clips[c].path.display().to_string())
                .unwrap_or_default();
            warn(
                warning(
                    "clip_ended_early",
                    format!("{name} ended earlier than expected; its last picture was held"),
                    clip,
                ),
                &mut *events,
            );
        }
    }

    events(Event::Stage {
        stage: Stage::Verifying,
    });
    verify::verify(tools, &rendered, &plan, cancel)?;

    events(Event::Stage {
        stage: Stage::Finishing,
    });
    cancel.check()?;
    let size_bytes = std::fs::metadata(&rendered).map(|m| m.len()).unwrap_or(0);
    let output = move_into_place(&rendered, &destination, project.output.overwrite)?;
    if options.keep_work_dir {
        let kept = work.keep();
        tracing::info!(path = %kept.display(), "kept work folder");
    }
    events(Event::Progress {
        fraction: 1.0,
        stage: Stage::Finishing,
        done: plan.total_frames,
        total: plan.total_frames,
        fps: None,
        eta_seconds: Some(0.0),
        clip: None,
    });
    events(Event::Done {
        output: output.clone(),
        duration_seconds: plan.duration_seconds(),
        size_bytes,
    });
    Ok(RenderOutcome {
        output,
        width: plan.width,
        height: plan.height,
        fps: plan.fps,
        frames: plan.total_frames,
        duration_seconds: plan.duration_seconds(),
        size_bytes,
        video_encoder: video_encoder.id,
        audio_encoder,
        loudness,
        warnings,
    })
}

/// The output path with `.mp4`, its folder created, and a free name unless
/// overwriting.
fn destination_path(requested: &Path, overwrite: bool) -> Result<PathBuf> {
    let mut path = requested.to_path_buf();
    if path.extension().is_none() {
        path.set_extension("mp4");
    }
    std::fs::create_dir_all(folder_of(&path))
        .map_err(|e| Error::io(format!("creating {}", folder_of(&path).display()), e))?;
    if overwrite {
        return Ok(path);
    }
    Ok((1..)
        .map(|n| numbered(&path, n))
        .find(|candidate| !candidate.exists())
        .expect("some number is free"))
}

fn folder_of(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// `Movie.mp4`, `Movie (2).mp4`, `Movie (3).mp4`…
fn numbered(path: &Path, n: u32) -> PathBuf {
    if n < 2 {
        return path.to_path_buf();
    }
    let text = |part: Option<&std::ffi::OsStr>| {
        part.map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    path.with_file_name(format!(
        "{} ({n}).{}",
        text(path.file_stem()),
        text(path.extension())
    ))
}

/// Move the verified file into place without ever showing a partial movie at
/// the destination or replacing a file that appeared in the meantime.
fn move_into_place(from: &Path, to: &Path, overwrite: bool) -> Result<PathBuf> {
    if same_volume(from, folder_of(to))
        && let Ok(saved) = claim(from, to, overwrite)
    {
        return Ok(saved);
    }
    // Another volume: copy next to the destination, then rename there.
    let copying = |e| Error::io(format!("copying the movie to {}", to.display()), e);
    let partial = tempfile::Builder::new()
        .prefix(".")
        .suffix(".partial")
        .tempfile_in(folder_of(to))
        .map_err(copying)?
        .into_temp_path();
    std::fs::copy(from, &partial).map_err(copying)?;
    File::open(&partial)
        .and_then(|f| f.sync_all())
        .map_err(copying)?;
    let saved = claim(&partial, to, overwrite)
        .map_err(|e| Error::io(format!("saving {}", to.display()), e))?;
    let _ = std::fs::remove_file(from);
    Ok(saved)
}

/// Rename `from` to `to`, or to the first free numbered name. A free name is
/// reserved with an empty file first, which works on every file system,
/// including the exFAT drives that have neither hard links nor exclusive
/// renames.
fn claim(from: &Path, to: &Path, overwrite: bool) -> std::io::Result<PathBuf> {
    if overwrite {
        std::fs::rename(from, to)?;
        return Ok(to.to_path_buf());
    }
    let mut n = 1;
    loop {
        let candidate = numbered(to, n);
        match File::create_new(&candidate) {
            Ok(reserved) => {
                drop(reserved);
                return match std::fs::rename(from, &candidate) {
                    Ok(()) => Ok(candidate),
                    Err(e) => {
                        let _ = std::fs::remove_file(&candidate);
                        Err(e)
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

/// The closest folder of `path` that already exists.
fn existing(path: &Path) -> Option<&Path> {
    path.ancestors().find(|p| p.exists())
}

fn available(path: &Path) -> Option<u64> {
    fs4::available_space(existing(path)?).ok()
}

/// Whether a file can be renamed from `a` to `b` without copying it.
fn same_volume(a: &Path, b: &Path) -> bool {
    let (Some(a), Some(b)) = (existing(a), existing(b)) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((a.metadata(), b.metadata()), (Ok(a), Ok(b)) if a.dev() == b.dev())
    }
    #[cfg(not(unix))]
    {
        let root = |p: &Path| {
            let full = p.canonicalize().ok()?;
            full.components()
                .next()
                .map(|c| c.as_os_str().to_ascii_lowercase())
        };
        matches!((root(a), root(b)), (Some(a), Some(b)) if a == b)
    }
}

/// Make sure the work folder and destination have room.
fn check_space(
    plan: &RenderPlan,
    project: &Project,
    work: &Path,
    destination: &Path,
) -> Result<()> {
    const MARGIN: u64 = 64 * 1024 * 1024;
    let kbps = f64::from(video_bitrate_kbps(
        plan.width,
        plan.height,
        plan.fps,
        project.output.quality,
    ));
    let movie = ((kbps * 1.5 + 256.0) * 1000.0 / 8.0 * plan.duration_seconds()) as u64;
    // Mixed, limited and finished soundtracks as 32-bit float stereo at 48 kHz.
    // They are deleted before the picture is written.
    let sound = plan.total_samples() * 8 * 3;
    let folder = folder_of(destination);
    let (work_free, folder_free) = (available(work), available(folder));
    // Volumes that share one pool of free space (APFS) report the same number.
    let shared_pool =
        matches!((work_free, folder_free), (Some(a), Some(b)) if a.abs_diff(b) < MARGIN);
    let mut needs = vec![(work, work_free, movie.max(sound) + MARGIN)];
    if !same_volume(work, folder) {
        if shared_pool {
            needs[0].2 = (movie * 2).max(sound) + MARGIN;
        }
        needs.push((folder, folder_free, movie + MARGIN));
    }
    for (path, free, needed) in needs {
        if let Some(free) = free
            && free < needed
        {
            return Err(Error::DiskFull {
                path: path.to_path_buf(),
                needed_mb: needed / 1_048_576,
                available_mb: free / 1_048_576,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_gets_extension_and_free_name() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = dir.path().join("Summer");
        assert_eq!(
            destination_path(&wanted, false).unwrap(),
            dir.path().join("Summer.mp4")
        );
        std::fs::write(dir.path().join("Summer.mp4"), b"x").unwrap();
        std::fs::write(dir.path().join("Summer (2).mp4"), b"x").unwrap();
        assert_eq!(
            destination_path(&wanted, false).unwrap(),
            dir.path().join("Summer (3).mp4")
        );
        assert_eq!(
            destination_path(&wanted, true).unwrap(),
            dir.path().join("Summer.mp4")
        );
    }

    #[test]
    fn moves_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("work.mp4");
        std::fs::write(&src, b"movie").unwrap();
        std::fs::write(dir.path().join("Out.mp4"), b"old").unwrap();
        let out = move_into_place(&src, &dir.path().join("Out.mp4"), false).unwrap();
        assert_eq!(out, dir.path().join("Out (2).mp4"));
        assert_eq!(std::fs::read(dir.path().join("Out.mp4")).unwrap(), b"old");
        assert!(!src.exists());
        std::fs::write(&src, b"again").unwrap();
        let out = move_into_place(&src, &dir.path().join("Out.mp4"), true).unwrap();
        assert_eq!(std::fs::read(out).unwrap(), b"again");
    }

    #[test]
    fn a_failed_claim_leaves_no_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = dir.path().join("Out.mp4");
        assert!(claim(&dir.path().join("missing.mp4"), &wanted, false).is_err());
        assert!(!wanted.exists());
    }

    #[test]
    fn volumes_are_compared_through_missing_folders() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not/yet/created");
        assert!(same_volume(dir.path(), &missing));
        assert_eq!(existing(&missing), Some(dir.path()));
    }

    /// Set `TEST_OTHER_VOLUME` to a folder on a different volume, ideally exFAT.
    #[test]
    #[ignore = "needs a second volume"]
    fn moves_to_another_volume_without_overwriting() {
        let other = PathBuf::from(std::env::var("TEST_OTHER_VOLUME").unwrap());
        let folder = tempfile::tempdir_in(other).unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert!(!same_volume(dir.path(), folder.path()));
        let src = dir.path().join("work.mp4");
        std::fs::write(&src, b"movie").unwrap();
        std::fs::write(folder.path().join("Out.mp4"), b"old").unwrap();
        let out = move_into_place(&src, &folder.path().join("Out.mp4"), false).unwrap();
        assert_eq!(out, folder.path().join("Out (2).mp4"));
        assert_eq!(std::fs::read(&out).unwrap(), b"movie");
        assert!(!src.exists());
        // macOS adds `._` companions on file systems without extended attributes.
        let mut names: Vec<_> = std::fs::read_dir(folder.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.starts_with("._"))
            .collect();
        names.sort();
        assert_eq!(names, ["Out (2).mp4", "Out.mp4"]);
    }
}
