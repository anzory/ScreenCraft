//! Guided exports operate on a saved package snapshot and produce independent editable packages.

use screencraft_control::{
    GuidedExportParams, GuidedExportResult, GuidedVariant, GuidedVariantResult,
};
use screencraft_core::{
    project::{Annotation, MusicClip, Project, Slice},
    timeline,
};
use screencraft_engine::{
    export::{export_project_with_frame, ExportOptions},
    Package,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
};

const MAX_DURATION_MS: f64 = 900_000.0;
const MOTION_SPEED: f64 = 1.5;
const HOLD_SCALE: f64 = 0.001;

struct Plan {
    project: Project,
    cover_frame: usize,
}

fn path_label(label: &str, range: std::ops::RangeInclusive<usize>, underscores: bool) -> bool {
    let ascii = |c: u8| c.is_ascii_alphanumeric() || c == b'-' || (underscores && c == b'_');
    let upper = label.to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&upper.as_str())
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.as_bytes()[3].is_ascii_digit());
    range.contains(&label.len())
        && label.bytes().all(ascii)
        && label.as_bytes()[0].is_ascii_alphanumeric()
        && !reserved
}

fn plain_text(
    text: &str,
    max_chars: usize,
    allow_line_break: bool,
    font: &screencraft_render::text::Font<'_>,
) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= max_chars
        && text
            .chars()
            .all(|ch| (allow_line_break && ch == '\n') || (!ch.is_control() && font.supports(ch)))
}

fn prepare(source: &Project, variant: &GuidedVariant, fps: u32) -> Result<Plan, String> {
    if !(1..=32).contains(&variant.cues.len()) {
        return Err("Each variant needs 1 to 32 cues.".into());
    }
    let font = screencraft_render::text::Font::at_weight(700.0)
        .ok_or("A system font is required to render guided cards.")?;
    let mut project = source.clone();
    project.id = uuid::Uuid::new_v4().to_string();
    project.name = format!("{} ({})", source.name, variant.locale);
    project.scene.slices.clear();
    let mut hold_time = 0.0;
    let mut cover_frame = None;
    let mut clip_ranges = Vec::new();
    let id = |suffix: &str| format!("guide-{}-{suffix}", project.id);
    let mut previous_resume = None;
    let mut previous_src = None;
    let mut cue_clips = Vec::new();
    for (cue_index, cue) in variant.cues.iter().enumerate() {
        let t = f64::from(cue.source_ms);
        let resume = f64::from(cue.resume_ms.unwrap_or(cue.source_ms));
        if resume < t
            || resume >= source.media.duration_ms
            || previous_resume.is_some_and(|prev| t < prev)
            || previous_src.is_some_and(|prev| t <= prev)
        {
            return Err(format!("Cue {cue_index} needs an increasing source_ms and a resume_ms between its source_ms and the end of the recording."));
        }
        previous_src = Some(t);
        previous_resume = Some(resume);
        if ![cue.anchor.x, cue.anchor.y]
            .into_iter()
            .all(|value| (0.0..=1.0).contains(&value))
        {
            return Err(format!(
                "Cue {cue_index} anchor coordinates must be between 0 and 1."
            ));
        }
        if !(1..=4).contains(&cue.cards.len()) {
            return Err(format!("Cue {cue_index} needs 1 to 4 cards."));
        }
        let mut clips = source.scene.slices.iter().enumerate().filter(|(_, s)| {
            !s.disabled
                && !s.freeze
                && t >= s.source_start_ms
                && t < s.source_end_ms
                && resume <= s.source_end_ms
        });
        let (clip, _) = clips.next().ok_or_else(|| {
            format!("Cue {cue_index} and its resume time must fall in one enabled motion clip.")
        })?;
        if clips.next().is_some() {
            return Err(format!("Cue {cue_index} matches repeated source footage. Choose an unambiguous source time."));
        }
        cue_clips.push(clip);
    }
    for (clip_index, original) in source.scene.slices.iter().enumerate() {
        let first = project.scene.slices.len();
        if original.disabled || original.freeze {
            project.scene.slices.push(original.clone());
            clip_ranges.push(first..project.scene.slices.len());
            continue;
        }
        let mut motion = original.clone();
        motion.time_scale = MOTION_SPEED;
        motion.ramp = false;
        for (cue_index, cue) in variant
            .cues
            .iter()
            .enumerate()
            .filter(|(i, _)| cue_clips[*i] == clip_index)
        {
            let t = f64::from(cue.source_ms);
            if t > motion.source_start_ms {
                motion.source_end_ms = t;
                project.scene.slices.push(motion.clone());
            }
            for (card_index, card) in cue.cards.iter().enumerate() {
                let hold = f64::from(card.hold_ms);
                if !(250..=30_000).contains(&card.hold_ms)
                    || card.text.lines().count() > 4
                    || !plain_text(&card.text, 160, true, &font)
                    || card
                        .key
                        .as_ref()
                        .is_some_and(|key| !plain_text(key, 24, false, &font))
                {
                    return Err(format!("Cue {cue_index}, card {card_index} needs 250 to 30000 ms and supported text (1 to 160 characters across up to four lines, optional key up to 24 characters)."));
                }
                hold_time += hold;
                if cue_index == variant.cover.cue_index && card_index == variant.cover.card_index {
                    let effective = timeline::effective_duration_ms(&project.scene.slices);
                    cover_frame =
                        Some(((effective + hold / 2.0) * f64::from(fps) / 1000.0).round() as usize);
                }
                let slice_id = id(&format!("{cue_index}-{card_index}-hold"));
                let end = t + hold * HOLD_SCALE;
                project.scene.slices.push(Slice {
                    id: slice_id.clone(),
                    source_start_ms: t,
                    source_end_ms: end,
                    time_scale: HOLD_SCALE,
                    freeze: true,
                    freeze_source_ms: Some(t),
                    disable_smooth_mouse: true,
                    hide_cursor: original.hide_cursor,
                    ..Default::default()
                });
                project.scene.annotations.push(Annotation {
                    id: id(&format!("{cue_index}-{card_index}-card")),
                    kind: "guide".into(),
                    space: "content".into(),
                    source_start_ms: t,
                    source_end_ms: end,
                    x: cue.anchor.x,
                    y: cue.anchor.y,
                    text: card.text.trim().into(),
                    guide_key: card.key.as_deref().map(str::trim).map(String::from),
                    guide_slice_id: Some(slice_id),
                    fill: "#101820".into(),
                    font_size: 30.0,
                    anim: "none".into(),
                    ..Default::default()
                });
            }
            motion.id = id(&format!("{cue_index}-resume"));
            motion.transition = None;
            motion.source_start_ms = f64::from(cue.resume_ms.unwrap_or(cue.source_ms));
        }
        motion.source_end_ms = original.source_end_ms;
        if motion.source_end_ms > motion.source_start_ms {
            project.scene.slices.push(motion);
        }
        clip_ranges.push(first..project.scene.slices.len());
    }
    if hold_time > 300_000.0
        || timeline::effective_duration_ms(&project.scene.slices) > MAX_DURATION_MS
    {
        return Err(
            "Each variant allows at most five minutes of holds and fifteen minutes of playback."
                .into(),
        );
    }
    let old_duration = timeline::output_duration_ms(&source.scene.slices);
    if let Some(music) = project.scene.music.take() {
        if project.scene.music_clips.is_empty() {
            project.scene.music_clips.push(MusicClip {
                id: id("music"),
                file: music.file,
                name: "Music".into(),
                offset_ms: music.offset_ms,
                dur_ms: music.duration_ms,
                file_dur_ms: music.duration_ms,
                ..Default::default()
            });
        }
    }
    let mut new_starts = timeline::slice_output_starts(&project.scene.slices);
    new_starts.push(timeline::output_duration_ms(&project.scene.slices));
    let old_starts = timeline::slice_output_starts(&source.scene.slices);
    for clip in &mut project.scene.music_clips {
        let old_time = clip.offset_ms.clamp(0.0, old_duration);
        if let Some((source_time, index)) =
            timeline::output_to_source(&source.scene.slices, old_time)
        {
            // Look up within this clip's pieces so reordered source footage keeps its music cue.
            let range = clip_ranges[index].clone();
            let original = &source.scene.slices[index];
            if original.freeze || original.disabled {
                clip.offset_ms = new_starts[range.start] + (old_time - old_starts[index]);
                continue;
            }
            clip.offset_ms = new_starts[range.end];
            for i in range {
                let piece = &project.scene.slices[i];
                if source_time <= piece.source_start_ms {
                    clip.offset_ms = new_starts[i];
                    break;
                }
                if !piece.freeze && source_time < piece.source_end_ms {
                    clip.offset_ms =
                        new_starts[i] + (source_time - piece.source_start_ms) / piece.time_scale;
                    break;
                }
            }
        }
    }
    let cover_frame = cover_frame.ok_or("The cover does not identify a card in this variant.")?;
    Ok(Plan {
        project,
        cover_frame,
    })
}

struct NewDirectory<'a> {
    path: &'a Path,
    finished: bool,
}

impl Drop for NewDirectory<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = fs::remove_dir_all(self.path);
        }
    }
}

fn copyable_media(package: &Package, project: &Project) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let listed = [
        Some(project.media.screen.as_str()),
        project.media.camera.as_deref(),
        project.media.mic.as_deref(),
    ];
    let mut files: BTreeSet<_> = listed.into_iter().flatten().collect();
    files.extend(project.scene.music.iter().map(|m| m.file.as_str()));
    files.extend(project.scene.music_clips.iter().map(|m| m.file.as_str()));
    let optional_input = project.media.input.as_str();
    let input_is_optional = !files.contains(optional_input);
    if !optional_input.is_empty() {
        files.insert(optional_input);
    }
    let root = package
        .dir
        .canonicalize()
        .map_err(|e| format!("Cannot open the source package directory: {e}"))?;
    let mut media = Vec::new();
    for name in files {
        let relative = Path::new(name);
        let valid_component = |component| match component {
            Component::Normal(value) => {
                let value = value.to_string_lossy();
                !value.contains(':')
                    && !value.ends_with(['.', ' '])
                    && !value.eq_ignore_ascii_case("project.json")
                    && !value.eq_ignore_ascii_case("project.json.tmp")
            }
            _ => false,
        };
        if relative.as_os_str().is_empty() || !relative.components().all(valid_component) {
            return Err(format!("Invalid project media path: {name}"));
        }
        let from = match root.join(relative).canonicalize() {
            Ok(path) => path,
            Err(e)
                if input_is_optional
                    && name == optional_input
                    && e.kind() == std::io::ErrorKind::NotFound =>
            {
                continue
            }
            Err(e) => return Err(format!("Cannot read project media {name}: {e}")),
        };
        if !from.starts_with(&root) || !from.is_file() {
            return Err(format!(
                "Project media is outside the saved package or is not a file: {name}"
            ));
        }
        media.push((from, relative.to_owned()));
    }
    Ok(media)
}

pub(crate) fn export(
    source_dir: &Path,
    params: GuidedExportParams,
    running: impl Fn() -> bool,
) -> Result<GuidedExportResult, String> {
    if !path_label(&params.output_name, 1..=64, true) || !(1..=4).contains(&params.variants.len()) {
        return Err("Choose one to four variants and a new output_name of letters, digits, hyphens or underscores.".into());
    }
    let opts = ExportOptions {
        resolution: params.resolution.unwrap_or(720),
        fps: params.fps.unwrap_or(30),
        ..Default::default()
    };
    if !(360..=1080).contains(&opts.resolution) || !(24..=60).contains(&opts.fps) {
        return Err("Resolution must be 360 to 1080 pixels and fps must be 24 to 60.".into());
    }
    let source_package = Package::open(source_dir);
    let (mut source, _) = source_package.load_for_edit()?;
    if !(0.0..=MAX_DURATION_MS).contains(&source.media.duration_ms)
        || source.media.duration_ms == 0.0
        || source.media.width == 0
        || source.media.height == 0
    {
        return Err("Guided export needs a saved recording at most fifteen minutes long.".into());
    }
    if source.scene.slices.is_empty() {
        source.scene.slices = Project::from_recording(&source.name, source.media.clone())
            .scene
            .slices;
    }
    if source.scene.slices.len() > 4096
        || source.scene.slices.iter().any(|s| {
            !s.source_start_ms.is_finite()
                || !s.source_end_ms.is_finite()
                || !s.time_scale.is_finite()
                || s.source_start_ms < 0.0
                || s.source_end_ms < s.source_start_ms
                || s.time_scale <= 0.0
        })
    {
        return Err(
            "The source project contains invalid clips or too many clips for guided export.".into(),
        );
    }
    let (width, height) = screencraft_render::output_size(&source, opts.resolution);
    if width > 3840 || height > 3840 {
        return Err("The source aspect ratio makes the export larger than 3840 pixels. Choose a lower resolution.".into());
    }
    let files = copyable_media(&source_package, &source)?;
    let mut locales = BTreeSet::new();
    let mut plans = Vec::new();
    for variant in &params.variants {
        if !path_label(&variant.locale, 2..=24, false)
            || !locales.insert(variant.locale.to_ascii_lowercase())
        {
            return Err(
                "Each variant must have a unique safe locale such as en, ru or pt-BR.".into(),
            );
        }
        let mut plan =
            prepare(&source, variant, opts.fps).map_err(|e| format!("{}: {e}", variant.locale))?;
        plan.project.config.output.fps = opts.fps;
        plan.project.config.output.resolution = opts.resolution;
        plan.project.config.output.format = "mp4".into();
        plans.push(plan);
    }
    if !running() {
        return Err("Guided export cancelled.".into());
    }
    let parent = source_dir
        .parent()
        .ok_or("Cannot find the directory containing the source package.")?;
    let output = parent.join(&params.output_name);
    fs::create_dir(&output).map_err(|e| {
        format!(
            "Cannot create a new output directory {}: {e}",
            output.display()
        )
    })?;
    let mut guard = NewDirectory {
        path: &output,
        finished: false,
    };
    let mut variants = Vec::new();
    for (variant, plan) in params.variants.into_iter().zip(plans) {
        if !running() {
            return Err("Guided export cancelled.".into());
        }
        let locale = variant.locale;
        let package = Package::open(output.join(format!("{locale}.screencraft")));
        fs::create_dir(&package.dir).map_err(|e| e.to_string())?;
        for (from, relative) in &files {
            if !running() {
                return Err("Guided export cancelled.".into());
            }
            let to = package.dir.join(relative);
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let copy = || -> std::io::Result<()> {
                // Content only: cloned media stays writable even when the archive is read-only.
                let mut input = fs::File::open(from)?;
                let mut output = fs::File::create_new(&to)?;
                std::io::copy(&mut input, &mut output)?;
                Ok(())
            };
            copy().map_err(|e| format!("Cannot copy {}: {e}", relative.display()))?;
        }
        package.save_project(&plan.project)?;
        let video = output.join(format!("{locale}.mp4"));
        let cover = output.join(format!("{locale}.webp"));
        let (report, rgba) = export_project_with_frame(
            &package,
            &plan.project,
            &opts,
            &video,
            |_| running(),
            plan.cover_frame,
        )?;
        if !running() {
            return Err("Guided export cancelled.".into());
        }
        image::save_buffer_with_format(
            &cover,
            &rgba,
            report.width,
            report.height,
            image::ColorType::Rgba8,
            image::ImageFormat::WebP,
        )
        .map_err(|e| format!("Cannot save the WebP cover: {e}"))?;
        variants.push(GuidedVariantResult {
            locale,
            project_path: package.dir.to_string_lossy().into_owned(),
            video_path: video.to_string_lossy().into_owned(),
            cover_path: cover.to_string_lossy().into_owned(),
            cover_frame: plan.cover_frame,
            duration_ms: (report.frames as f64 * 1000.0 / f64::from(opts.fps)).round() as u64,
            width: report.width,
            height: report.height,
            fps: opts.fps,
        });
    }
    if !running() {
        return Err("Guided export cancelled.".into());
    }
    guard.finished = true;
    Ok(GuidedExportResult {
        source_project: source_dir.to_string_lossy().into_owned(),
        output_directory: output.to_string_lossy().into_owned(),
        variants,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use screencraft_core::{input::InputLog, project::Media, track::compute_track};
    use serde_json::json;

    fn variant() -> GuidedVariant {
        serde_json::from_value(json!({
            "locale": "en",
            "cues": [{
                "source_ms": 600, "resume_ms": 900, "anchor": {"x": 1.0, "y": 1.0},
                "cards": [{"text": "Open the editor", "hold_ms": 600}, {"text": "Save the file", "key": "Ctrl + S", "hold_ms": 400}]
            }],
            "cover": {"cue_index": 0, "card_index": 1}
        })).unwrap()
    }

    #[test]
    fn guided_holds_keep_the_selected_laser_and_source_visibility() {
        let mut source = Project::from_recording("Laser", Media { duration_ms: 3000., ..Default::default() });
        source.config.cursor.style = "laser".into();
        source.config.cursor.color = Some("#00ff00".into());
        source.config.cursor.size = 80.;
        let mut input = InputLog { bounds: source.media.bounds, ..Default::default() };
        input.moves.push(screencraft_core::input::MoveEvent {
            t: 0., x: 960., y: 540., cursor: Default::default(),
        });
        for hide in [false, true] {
            source.scene.slices[0].hide_cursor = hide;
            let plan = prepare(&source, &variant(), 30).unwrap();
            assert_eq!(plan.project.config.cursor, source.config.cursor);
            let track = compute_track(&plan.project, &input, 30.);
            let frame = screencraft_render::build_scene(&plan.project, &track, plan.cover_frame, (640, 360));
            assert_eq!(frame.cursor.is_none(), hide);
            if let Some(cursor) = frame.cursor {
                assert_eq!(cursor.style, screencraft_render::cursors::style_index("laser"));
            }
        }
    }

    #[test]
    fn edits_keep_source_and_freeze_the_same_frame_across_localized_cards() {
        let source = Project::from_recording(
            "Source",
            Media {
                duration_ms: 3000.0,
                ..Default::default()
            },
        );
        let plan = prepare(&source, &variant(), 30).unwrap();
        assert_eq!(source.scene.slices.len(), 1);
        assert!(source.scene.annotations.is_empty());
        let restored: Project =
            serde_json::from_value(serde_json::to_value(&plan.project).unwrap()).unwrap();
        let track = compute_track(&restored, &InputLog::default(), 30.0);
        assert!((track.duration_ms - 2800.0).abs() < 1e-8);
        assert_eq!(track.t_src[0], 0.0);
        assert_eq!(track.t_src[6], 300.0);
        assert_eq!(track.t_src[15], 600.0);
        assert_eq!(track.t_src[35], 600.0);
        assert_eq!(track.t_src[43], 950.0);
        assert_eq!(plan.cover_frame, 36);

        let before = screencraft_render::build_scene(&restored, &track, 11, (640, 360));
        let first = screencraft_render::build_scene(&restored, &track, 15, (640, 360));
        let second =
            screencraft_render::build_scene(&restored, &track, plan.cover_frame, (640, 360));
        let after = screencraft_render::build_scene(&restored, &track, 43, (640, 360));
        assert!(before.layers.bounds.is_empty());
        assert!(after.layers.bounds.is_empty());
        assert_eq!(first.layers.bounds.len(), 1);
        assert_eq!(second.layers.bounds.len(), 1);
        assert_eq!(first.layers.bounds[0].id, restored.scene.annotations[0].id);
        assert_eq!(second.layers.bounds[0].id, restored.scene.annotations[1].id);
        let [x, y, w, h] = second.layers.bounds[0].rect;
        assert!(x > 0.0 && y > 0.0 && x + w < 640.0 && y + h < 360.0);
        assert!(second.layers.top.is_some());
    }

    #[test]
    fn long_words_and_keycaps_stay_inside_small_square_frames() {
        let source = Project::from_recording(
            "Source",
            Media {
                duration_ms: 3000.0,
                ..Default::default()
            },
        );
        let mut input = variant();
        input.cues[0].cards[1].text = "W".repeat(160);
        input.cues[0].cards[1].key = Some("W".repeat(24));
        let plan = prepare(&source, &input, 30).unwrap();
        let track = compute_track(&plan.project, &InputLog::default(), 30.0);
        let scene =
            screencraft_render::build_scene(&plan.project, &track, plan.cover_frame, (360, 360));
        let [x, y, w, h] = scene.layers.bounds[0].rect;
        assert!(x > 0.0 && y > 0.0 && x + w < 360.0 && y + h < 360.0);
    }

    #[test]
    fn invalid_resume_anchor_and_cover_fail_before_output_creation() {
        let source = Project::from_recording(
            "Source",
            Media {
                duration_ms: 3000.0,
                ..Default::default()
            },
        );
        let mut input = variant();
        input.cues[0].resume_ms = Some(500);
        assert!(prepare(&source, &input, 30)
            .err()
            .unwrap()
            .contains("resume_ms"));
        input.cues[0].resume_ms = None;
        input.cues[0].anchor.x = 1.01;
        assert!(prepare(&source, &input, 30)
            .err()
            .unwrap()
            .contains("anchor"));
        input.cues[0].anchor.x = 0.5;
        input.cover.card_index = 2;
        assert!(prepare(&source, &input, 30)
            .err()
            .unwrap()
            .contains("cover"));
    }

    #[test]
    fn export_cleans_new_output_and_protects_existing_files() {
        let dir =
            std::env::temp_dir().join(format!("screencraft-guided-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let _dir = NewDirectory {
            path: &dir,
            finished: false,
        };
        let source = Package::open(dir.join("Source.screencraft"));
        fs::create_dir(&source.dir).unwrap();
        fs::write(
            source.dir.join("screen.mp4"),
            b"invalid recording used to exercise export cleanup",
        )
        .unwrap();
        source
            .save_project(&Project::from_recording(
                "Source",
                Media {
                    duration_ms: 3000.0,
                    ..Default::default()
                },
            ))
            .unwrap();
        let original = fs::read(source.project_path()).unwrap();
        let pending = dir.join("Guides");
        let input = || GuidedExportParams {
            source_project: None,
            output_name: "Guides".into(),
            variants: vec![variant()],
            resolution: None,
            fps: None,
        };
        fs::create_dir(&pending).unwrap();
        fs::write(pending.join("existing"), b"keep me").unwrap();
        assert!(export(&source.dir, input(), || true)
            .err()
            .unwrap()
            .contains("new output directory"));
        assert_eq!(fs::read(pending.join("existing")).unwrap(), b"keep me");
        fs::remove_dir_all(&pending).unwrap();
        assert!(export(&source.dir, input(), || true).is_err());
        assert!(!pending.exists());
        assert_eq!(fs::read(source.project_path()).unwrap(), original);
        assert!(export(&source.dir, input(), || false)
            .err()
            .unwrap()
            .contains("cancelled"));
        assert!(!pending.exists());

        let mut future: serde_json::Value = serde_json::from_slice(&original).unwrap();
        future["scene"]["future_scene_setting"] = serde_json::json!(true);
        let future = serde_json::to_vec(&future).unwrap();
        fs::write(source.project_path(), &future).unwrap();
        assert!(export(&source.dir, input(), || true)
            .err()
            .unwrap()
            .contains("future_scene_setting"));
        assert!(!pending.exists());
        assert_eq!(fs::read(source.project_path()).unwrap(), future);
    }
}
