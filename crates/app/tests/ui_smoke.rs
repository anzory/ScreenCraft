//! Renders the real UI headlessly and checks it draws something sensible.

use screencraft::{app::App, editor::EditorState, headless::Headless};
use screencraft_core::project::{Media, Project, Rect};
use screencraft_encode::color::{to_i420, PixelOrder};
use screencraft_encode::{
    Container, Effort, ExportSettings, Exporter, FileSink, HwPreference, Sink, VideoCodec, VideoConfig,
};
use screencraft_engine::Package;

fn headless() -> Option<Headless> {
    match Headless::new([1280, 800], 1.0) {
        Ok(h) => Some(h),
        Err(e) => {
            eprintln!("skipping UI test: {e}");
            None
        }
    }
}

fn distinct_colours(px: &[u8]) -> usize {
    let mut set = std::collections::HashSet::new();
    for p in px.chunks_exact(4).step_by(37) {
        set.insert([p[0] >> 3, p[1] >> 3, p[2] >> 3]);
    }
    set.len()
}

fn make_package(dir: &std::path::Path) -> Package {
    let package = Package::open(dir.join("ui.screencraft"));
    std::fs::create_dir_all(&package.dir).unwrap();
    let (w, h, fps, frames) = (320u32, 180u32, 30u32, 30u32);
    let mut video = VideoConfig::new(VideoCodec::H264, w, h, fps);
    video.hardware = HwPreference::Software;
    video.effort = Effort::Fast;
    let mut ex = Exporter::new(ExportSettings { container: Container::Mp4, video, audio: vec![] }).unwrap();
    let mut sink = FileSink::create(&package.dir.join("screen.mp4")).unwrap();
    for f in 0..frames {
        let mut px = vec![255u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                px[o] = (x * 255 / w) as u8;
                px[o + 1] = (y * 255 / h) as u8;
                px[o + 2] = (f * 8) as u8;
            }
        }
        ex.push_video(&to_i420(&px, w, h, (w * 4) as usize, PixelOrder::Rgba, 1), (f as u64 * 1_000_000 / fps as u64) as i64)
            .unwrap();
        while let Some(op) = ex.poll() {
            sink.apply(&op).unwrap();
        }
    }
    let s = ex.finish().unwrap();
    while let Some(op) = ex.poll() {
        sink.apply(&op).unwrap();
    }
    let media = Media {
        duration_ms: s.duration_us as f64 / 1000.0,
        width: w,
        height: h,
        bounds: Rect { x: 0.0, y: 0.0, width: w as f64, height: h as f64 },
        ..Default::default()
    };
    package.save_project(&Project::from_recording("UI test", media)).unwrap();
    std::fs::write(package.dir.join("input.json"), b"{}").unwrap();
    package
}

#[test]
fn laser_edits_survive_undo_reopen_and_both_export_paths() {
    use screencraft::editor::EditorState;
    use screencraft_core::input::{InputLog, MoveEvent};
    use screencraft_engine::{export::{export_project_with_frame, ExportOptions}, export_project, VideoSource};
    use screencraft_render::{build_scene, Compositor};

    let Some(head) = headless() else { return };
    let dir = std::env::temp_dir().join(format!("sc-laser-{}", uuid::Uuid::new_v4()));
    let package = make_package(&dir);
    let input = InputLog {
        bounds: package.load_project().unwrap().media.bounds,
        moves: vec![MoveEvent { t: 0., x: 160., y: 90., cursor: Default::default() }],
        ..Default::default()
    };
    std::fs::write(package.dir.join("input.json"), serde_json::to_vec(&input).unwrap()).unwrap();
    {
        let mut editor = EditorState::open(package.clone(), &head.ctx, head.state.clone()).unwrap();
        let old = editor.project.config.cursor.clone();
        editor.edit(|p| {
            p.config.cursor.style = "laser".into();
            p.config.cursor.color = Some("#00ff00".into());
            p.config.cursor.size = 80.;
        });
        editor.undo();
        assert_eq!(editor.project.config.cursor, old);
        editor.redo();
        assert_eq!(editor.project.config.cursor.style, "laser");
        assert!(editor.save_now());
    }

    let project = package.load_project().unwrap();
    assert_eq!(project.config.cursor.color.as_deref(), Some("#00ff00"));
    let opts = ExportOptions {
        resolution: 180, fps: 30, audio: false, effort: Effort::Fast,
        hardware: HwPreference::Software, threads: 2, ..Default::default()
    };
    let ordinary = dir.join("ordinary.mp4");
    let guided = dir.join("cover.mp4");
    export_project(&package, &project, &opts, &ordinary, |_| true).unwrap();
    let (report, cover) = export_project_with_frame(&package, &project, &opts, &guided, |_| true, 15).unwrap();
    let (w, h) = (report.width, report.height);
    let green_pixels = |rgba: &[u8]| {
        let mut green = 0;
        for y in h / 2 - 12..h / 2 + 12 {
            for x in w / 2 - 12..w / 2 + 12 {
                let i = ((y * w + x) * 4) as usize;
                let p = &rgba[i..i+3];
                if p[1] > 170 && p[1].saturating_sub(p[0].max(p[2])) > 75 {
                    green += 1;
                }
            }
        }
        green
    };
    {
        let mut editor = EditorState::open(package.clone(), &head.ctx, head.state.clone()).unwrap();
        let scene = build_scene(&project, editor.track(), 30, (w, h));
        let mut gpu = Compositor::headless().unwrap();
        let mut source = VideoSource::open(&package.screen_path(&project)).unwrap();
        gpu.upload(&source.frame_at(500.).unwrap());
        gpu.render(&scene);
        let preview = gpu.read_rgba().unwrap();
        assert!(green_pixels(&preview) >= 8, "missing laser in editor scene");
        assert_eq!(green_pixels(&preview), green_pixels(&cover));
    }
    for path in [ordinary, guided] {
        let mut video = VideoSource::open(&path).unwrap();
        let pic = video.frame(15).unwrap();
        assert_eq!((pic.width, pic.height), (w, h));
        let mut rgba = vec![0; (w * h * 4) as usize];
        screencraft_encode::color::i420_to_rgba(&pic, &mut rgba, 1);
        assert!(green_pixels(&rgba) >= 8, "missing laser in {}", path.display());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn home_screen_renders() {
    let Some(mut head) = headless() else { return };
    let mut app = App::new_headless(&head.ctx, head.state.clone());
    let px = head.frame(|ui| app.draw(ui));
    assert_eq!(px.len(), 1280 * 800 * 4);
    assert!(distinct_colours(&px) > 5, "home screen looks blank");
}

#[test]
fn editor_renders_the_recording_through_the_compositor() {
    let Some(mut head) = headless() else { return };
    let dir = std::env::temp_dir().join(format!("sc-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let package = make_package(&dir);

    let mut app = App::new_headless(&head.ctx, head.state.clone());
    app.open_package(&head.ctx, package.dir.clone());
    app.dev_seek(500.0);
    // Give the decode worker time to deliver, drawing frames meanwhile.
    let mut px = Vec::new();
    for _ in 0..40 {
        px = head.frame(|ui| app.draw(ui));
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    // The preview shows a colourful gradient, so many distinct colours appear.
    assert!(distinct_colours(&px) > 40, "preview did not render ({} colours)", distinct_colours(&px));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_save_preserves_unsaved_edits_and_the_external_project() {
    let Some(head) = headless() else { return };
    let dir = std::env::temp_dir().join(format!("sc-ui-revision-{}", std::process::id()));
    let package = make_package(&dir);
    {
        let mut editor = EditorState::open(package.clone(), &head.ctx, head.state.clone()).unwrap();
        editor.edit(|project| project.name = "Unsaved editor changes".into());
        let (mut external, mut revision) = package.load_for_edit().unwrap();
        external.name = "Changed by another editor".into();
        package.save_revision(&external, &mut revision).unwrap();
        let saved = std::fs::read(package.project_path()).unwrap();

        assert!(!editor.save_now());
        assert!(editor.dirty);
        assert!(editor.error.as_deref().is_some_and(|error| error.contains("Could not save project")));
        assert_eq!(editor.project.name, "Unsaved editor changes");
        assert_eq!(std::fs::read(package.project_path()).unwrap(), saved);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
